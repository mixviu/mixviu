// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Explicit inherited-descriptor fake seat. Only enabled by the registered
//! test variable; it never opens a seat or performs a KMS ioctl. Renderer
//! transfer, GPU_BINDING borrowing, frame timers and session edges are real.
use smithay::{
    backend::{
        allocator::gbm::GbmDevice,
        drm::{DrmDeviceFd, DrmNode},
    },
    output::Output,
    reexports::calloop::{
        Interest, Mode, PostAction,
        generic::Generic,
        timer::{TimeoutAction, Timer},
    },
    utils::DeviceFd,
};
use std::{
    cell::RefCell,
    fs::OpenOptions,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::net::UnixDatagram,
    },
    rc::Rc,
};
use world::state::{Loop, StateDRMBinding};

struct Seat {
    #[cfg(feature = "test-support")]
    deferred_departure: Vec<(Option<u64>, Option<u64>, bool)>,
    output: Output,
    render_node: String,
    reply: UnixDatagram,
    binding: Option<Rc<RefCell<StateDRMBinding>>>,
    handovers: u8,
    failures: usize,
    retry: super::activation::Backoff,
}

fn activate(seat: &Rc<RefCell<Seat>>, state: &mut Loop, ack: u8) {
    let mut fixture = seat.borrow_mut();
    if fixture.failures > 0 {
        fixture.failures -= 1;
        let delay = fixture.retry.next();
        let seat = seat.clone();
        state
            .loop_handle
            .insert_source(Timer::from_duration(delay), move |_, _, state| {
                activate(&seat, state, ack);
                TimeoutAction::Drop
            })
            .expect("fake seat retry");
        return;
    }
    if fixture.binding.is_none() {
        // Use the same chrome initialisation as native::wire::entry::wire.
        // A seat attachment must retain the look already accepted offscreen.
        decor::window::initialise(
            decor::ChromeStyle::from_name(&state.inner.preference.chrome_style).unwrap_or_default(),
        );
        let renderer =
            headless::wire::take_renderer().expect("fixture takes the original renderer once");
        let node = DrmNode::from_path(&fixture.render_node).expect("fixture render node");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fixture.render_node)
            .expect("fixture render fd");
        let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
        let gbm = GbmDevice::new(fd).expect("fixture GBM");
        let mut gpus = render_gles::multigpu::factory::create_with(Some(renderer));
        render_gles::multigpu::factory::add_node(&mut gpus, node, gbm);
        drop(render_gles::multigpu::factory::single_renderer(
            &mut gpus, &node,
        ));
        let binding = Rc::new(RefCell::new(StateDRMBinding {
            gpus,
            primary: node,
        }));
        *state.inner.kernel.get_mut(&world::state::GPU_BINDING_MUT) = Some(binding.clone());
        fixture.binding = Some(binding);
        fixture.handovers += 1;
        info!("fake-seat: renderer handed over once");
    }
    native::wire::session::transition(state, true);
    headless::wire::follow_output(fixture.output.clone());
    headless::wire::fixture_presentation(state, true);
    let _ = fixture.reply.send(&[ack]);
}

pub fn install(
    state: &mut Loop,
    output: Output,
    render_node: &str,
    descriptor: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let fd: i32 = descriptor.parse()?;
    if fd < 3 {
        return Err("invalid fake-seat descriptor".into());
    }
    // SAFETY: explicitly transferred by the owned test child via fd:N.
    let socket = unsafe { UnixDatagram::from_raw_fd(fd) };
    socket.set_nonblocking(true)?;
    let seat = Rc::new(RefCell::new(Seat {
        #[cfg(feature = "test-support")]
        deferred_departure: Vec::new(),
        output,
        render_node: render_node.into(),
        reply: socket.try_clone()?,
        binding: None,
        handovers: 0,
        failures: 2,
        retry: Default::default(),
    }));
    #[cfg(feature = "test-support")]
    let mut press_snapshot = None;
    state.loop_handle.insert_source(
        Generic::new(socket, Interest::READ, Mode::Level),
        move |_, socket, state| {
            let mut command = [0; 9];
            let Ok(size) = socket.recv(&mut command) else {
                return Ok(PostAction::Continue);
            };
            #[cfg(feature = "test-support")]
            if size == 9 && command[0] == b'M' {
                let dx = i32::from_le_bytes(command[1..5].try_into().unwrap());
                let dy = i32::from_le_bytes(command[5..9].try_into().unwrap());
                native::wire::input::fixture_pointer_motion(state, dx, dy);
                let _ = socket.send(b"M");
                return Ok(PostAction::Continue);
            }
            #[cfg(feature = "test-support")]
            if matches!(size, 2 | 6) && command[0] == b'Y' {
                let position = if size == 6 {
                    (u16::from_le_bytes([command[2], command[3]]), u16::from_le_bytes([command[4], command[5]]))
                } else {
                    (260, 260)
                };
                if native::wire::input::fixture::contact(state, command[1], position) {
                    let _ = socket.send(b"Y");
                }
                return Ok(PostAction::Continue);
            }
            if size != 1 {
                return Ok(PostAction::Continue);
            }
            match command[0] {
                #[cfg(feature = "test-support")]
                b'p' => {
                    // Compare the full record across a Bus call without exposing it.
                    let press = &state.state.hover.last_press;
                    let unchanged = press.is_some() && *press == press_snapshot;
                    press_snapshot = press.clone();
                    let _ = socket.send(&[u8::from(unchanged)]);
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'e' => {
                    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
                    use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};
                    use world::comp::panels::{self, input::{Kind, Scope}};
                    let id = state.inner.comp.panels.holders.values().find_map(|h| h.id).unwrap();
                    let window = state.inner.comp.registry.windows().find(|r| r.app_id().is_some_and(|id| id.as_ref() == "focus-prior")).unwrap().id();
                    let resolve = |id| {
                        let SurfaceHandle::Wl(object) = state.inner.comp.registry.get(id).unwrap().handle() else { panic!("wl surface") };
                        WlSurface::from_id(&state.state.output.display_handle, object.clone()).unwrap()
                    };
                    let (panel, elsewhere) = (resolve(id), resolve(window));
                    let saved_input = state.inner.comp.panels.latest_input.clone();
                    let saved_authority = state.inner.comp.panels.input_authority.clone();
                    {
                        let _grant = Scope::with_deliberation(&mut state.inner.comp, Kind::Operator, false);
                        panels::note_input(&mut state.inner.comp, &panel, panels::input::serial());
                    }
                    assert!(panels::input_is_current(&panel, &state.inner.comp, None));
                    {
                        let _event = Scope::begin(&mut state.inner.comp, Kind::Revoke);
                        let serial = panels::input::serial();
                        panels::note_delivery(&mut state.inner.comp, &elsewhere, serial);
                        panels::note_delivery(&mut state.inner.comp, &panel, serial);
                        assert!(!panels::input_is_current(&panel, &state.inner.comp, None), "same-serial delivery resurrected old authority");
                    }
                    state.inner.comp.panels.latest_input = saved_input;
                    state.inner.comp.panels.input_authority = saved_authority;
                    state.inner.comp.registry.set_title(window, Some("physical-input-e".into())).unwrap();
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'v' | b'z' => {
                    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
                    use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};
                    let keyboard = state.state.seat.seat.get_keyboard().unwrap();
                    let before = keyboard.current_focus();
                    assert_eq!(world::comp::session_lock::active(state), command[0] == b'z');
                    let (key, holder) = state.inner.comp.panels.holders.iter().next().unwrap();
                    let (key, claim, id, mode) = (key.clone(), (holder.reporter.clone().unwrap(), holder.generation, surfaces::SeatKind::Human), holder.id.unwrap(), holder.mode.clone());
                    let SurfaceHandle::Wl(object) = state.inner.comp.registry.get(id).unwrap().handle() else { panic!("layer handle") };
                    let surface = WlSurface::from_id(&state.state.output.display_handle, object.clone()).unwrap();
                    {
                        let _input = world::comp::panels::input::Scope::begin(&mut state.inner.comp, world::comp::panels::input::Kind::Operator);
                        world::comp::panels::note_input(&mut state.inner.comp, &surface, world::comp::panels::input::serial());
                    }
                    state.inner.comp.panels.holders.get_mut(&key).unwrap().mode = "pinned".into();
                    state.inner.comp.panels.focus_owed.insert(key.clone(), claim);
                    if command[0] == b'v' {
                        use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1;
                        dispatcher::protocol_input::note_injected_input(&mut state.state, &zwp_virtual_keyboard_v1::Request::Key { time:1, key:30, state:1 });
                    }
                    policy_host::panel::service(state, std::time::Instant::now());
                    assert_eq!(keyboard.current_focus(), before, "owed grant ignored queued revoke or session lock");
                    state.inner.comp.panels.holders.get_mut(&key).unwrap().mode = mode;
                    let prior = state.inner.comp.registry.windows().find(|r| r.app_id().is_some_and(|id| id.as_ref() == "focus-prior")).unwrap().id();
                    state.inner.comp.registry.set_title(prior, Some(format!("physical-input-{}", command[0] as char).into())).unwrap();
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'o' | b'r' => {
                    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
                    use smithay::reexports::wayland_server::{
                        Resource, protocol::wl_surface::WlSurface,
                    };
                    let prior = state
                        .inner
                        .comp
                        .registry
                        .windows()
                        .find(|r| r.app_id().is_some_and(|id| id.as_ref() == "focus-prior"))
                        .unwrap()
                        .id();
                    if command[0] == b'o' {
                        let keyboard = state.state.seat.seat.get_keyboard().unwrap();
                        let panel = keyboard.current_focus().unwrap();
                        let target = state
                            .inner
                            .comp
                            .registry
                            .windows()
                            .find(|r| r.app_id().is_some_and(|id| id.as_ref() == "focus-top"))
                            .unwrap();
                        let SurfaceHandle::Wl(id) = target.handle() else {
                            panic!("window handle")
                        };
                        let target =
                            WlSurface::from_id(&state.state.output.display_handle, id.clone())
                                .unwrap();
                        state.state.focus_keyboard(
                            &keyboard,
                            Some(target.clone()),
                            smithay::utils::SERIAL_COUNTER.next_serial(),
                        );
                        state.state.focus_keyboard(
                            &keyboard,
                            Some(panel),
                            smithay::utils::SERIAL_COUNTER.next_serial(),
                        );
                        state.flush_surface_events();
                        // Enter the RPC handler before any service pass.
                        let (key, holder) = state.inner.comp.panels.holders.iter().find(|(_, h)| h.id == state.inner.comp.focused()).unwrap();
                        let request = comp_model::observation::PanelRequest { launch:false, keyboard:true, seat:None, output:key.0.clone(), edge:key.1.clone(), surface:holder.surface.clone(), holder:None, acquire:Some(false), mode:None, generation:holder.generation, release_serial:None, sender:holder.reporter.clone().unwrap(), sender_connection:holder.reporter_connection.clone() };
                        policy_host::panel::request(state, &request);
                        assert!(state.state.seat.seat.get_keyboard().unwrap().current_focus().as_ref() == Some(&target), "roundtrip retained stale saved return (release before service)");
                    }
                    let cleared = state.inner.comp.panels.input_authority.is_empty()
                        && state.inner.comp.panels.focus_owed.is_empty();
                    let title = if command[0] == b'r' && !cleared {
                        "physical-input-r-retained".to_owned()
                    } else {
                        format!("physical-input-{}", command[0] as char)
                    };
                    state
                        .inner
                        .comp
                        .registry
                        .set_title(prior, Some(title.into()))
                        .unwrap();
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'J' => {
                    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
                    use smithay::reexports::wayland_server::{
                        Resource, protocol::wl_surface::WlSurface,
                    };
                    let prior = state
                        .inner
                        .comp
                        .panels
                        .keyboard_returns
                        .values()
                        .find_map(|(_, prior)| *prior)
                        .unwrap();
                    let target = state
                        .inner
                        .comp
                        .registry
                        .windows()
                        .find(|r| r.app_id().is_some_and(|id| id.as_ref() == "focus-top"))
                        .unwrap();
                    let SurfaceHandle::Wl(id) = target.handle() else {
                        panic!("window handle")
                    };
                    let target =
                        WlSurface::from_id(&state.state.output.display_handle, id.clone()).unwrap();
                    let keyboard = state.state.seat.seat.get_keyboard().unwrap();
                    state.state.focus_keyboard(
                        &keyboard,
                        Some(target),
                        smithay::utils::SERIAL_COUNTER.next_serial(),
                    );
                    state.flush_surface_events();
                    // Hold this real, unguarded departure until after lock entry.
                    // This forces the ordering without a scheduler-dependent race.
                    let changes = std::mem::take(&mut state.inner.comp.panels.focus_changes);
                    assert!(
                        changes.last().is_some_and(|(_, _, guarded)| !guarded),
                        "departure after Escape dismissal stayed guarded"
                    );
                    seat.borrow_mut().deferred_departure = changes;
                    state
                        .inner
                        .comp
                        .registry
                        .set_title(prior, Some("physical-input-J".into()))
                        .unwrap();
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'K' => {
                    assert!(world::comp::session_lock::active(state));
                    state
                        .inner
                        .comp
                        .panels
                        .focus_changes
                        .extend(std::mem::take(&mut seat.borrow_mut().deferred_departure));
                    policy_host::panel::service(state, std::time::Instant::now());
                    let title = if state.inner.comp.panels.keyboard_returns.is_empty() {
                        "physical-input-K-cleared"
                    } else {
                        "physical-input-K-retained"
                    };
                    let prior = state
                        .inner
                        .comp
                        .registry
                        .windows()
                        .find(|r| r.app_id().is_some_and(|id| id.as_ref() == "focus-prior"))
                        .unwrap()
                        .id();
                    state
                        .inner
                        .comp
                        .registry
                        .set_title(prior, Some(title.into()))
                        .unwrap();
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'M' | b'I' | b'S' | b'C' => {
                    use seat::inject::{Abs, Injected, Rel, Scroll};
                    use smithay::backend::input::{AxisSource, InputEvent};
                    let window = state
                        .inner
                        .comp
                        .registry
                        .windows()
                        .find(|r| r.app_id().is_some_and(|id| id.as_ref() == "focus-prior"))
                        .unwrap()
                        .id();
                    if command[0] == b'M' {
                        // Physical routing, deliberately bypassing comp.input.* authority.
                        seat::pointer::input::motion::relative::<Injected>(
                            &Rel {
                                time: 1,
                                dx: 1.0,
                                dy: 0.0,
                            },
                            state,
                        );
                    } else if command[0] == b'I' {
                        let event = InputEvent::<Injected>::PointerMotionAbsolute {
                            event: Abs {
                                time: 1,
                                nx: 200.0 / 1280.0,
                                ny: 700.0 / 720.0,
                            },
                        };
                        seat::delegate::process_input_event(state, &event);
                    } else {
                        let event = InputEvent::<Injected>::PointerAxis {
                            event: Scroll {
                                time: 1,
                                horizontal: None,
                                vertical: (command[0] == b'C').then_some(1.0),
                                v120: (None, (command[0] == b'S').then_some(120)),
                                source: if command[0] == b'S' {
                                    AxisSource::Wheel
                                } else {
                                    AxisSource::Continuous
                                },
                            },
                        };
                        if command[0] == b'C' {
                            use world::comp::region::Run;
                            let deadline =
                                std::time::Instant::now() + std::time::Duration::from_secs(60);
                            // Region selection consumes scroll before the seat delegate.
                            // Not `region::begin`: its focus change would itself revoke
                            // the authority this scroll has to revoke.
                            state.inner.comp.region.lock_generation =
                                state.state.session_lock.generation();
                            state.inner.comp.region.run = Some(Run::new(
                                1,
                                0,
                                "headless-0".into(),
                                None,
                                (1280.0, 800.0),
                                1.0,
                                (0.0, 0.0),
                                deadline,
                                deadline,
                            ));
                            scenegraph::state::lifecycle::input(state, &event);
                            state.inner.comp.region.run = None;
                        } else {
                            seat::delegate::process_input_event(state, &event);
                        }
                    }
                    state
                        .inner
                        .comp
                        .registry
                        .set_title(
                            window,
                            Some(format!("physical-input-{}", command[0] as char).into()),
                        )
                        .unwrap();
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'W' => {
                    let comp = &mut state.inner.comp;
                    let mut returns = comp.panels.keyboard_returns.values();
                    let prior = returns.find_map(|(_, prior)| *prior).unwrap();
                    comp.registry.set_workspace(prior, 2).unwrap();
                    // The focus fixture observes applied state; no lossy ack wait.
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'G' => {
                    use seat::pointer::input::touch::{
                        backend::{AbsEvent, TouchEmu},
                        session,
                    };
                    use world::seat::gesture::touch::{Mode, Role};
                    state.inner.touch.upsert(0, (200.0, 200.0).into());
                    state.inner.touch.upsert(1, (220.0, 200.0).into());
                    state.inner.touch.role = Role::Gesture;
                    state.inner.touch.mode = Mode::None;
                    session::motion::<TouchEmu>(
                        &AbsEvent {
                            time: 1,
                            nx: 0.3,
                            ny: 0.3,
                        },
                        state,
                    );
                    state.inner.touch.reset();
                    let _ = socket.send(b"G");
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b't' => {
                    state.inner.touch.tool_mode = world::seat::gesture::touch::TouchMode::Pointer;
                    let _ = socket.send(b"t");
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'w' => {
                    decor::window::install_focus_policy(decor::window::FocusPolicy {
                        follows: false,
                        ..decor::window::focus_policy()
                    });
                    let _ = socket.send(b"w");
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b's' => {
                    policy_host::panel::service(state, std::time::Instant::now());
                    let focused = state.inner.comp.focused().expect("opening panel focused");
                    assert!(state.inner.comp.panels.keyboard_returns.remove(&focused).is_some());
                    let _ = socket.send(b"s");
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'j' => {
                    use dispatcher::wire::trait_::surface_event::SurfaceEvent;
                    let a = state.inner.comp.focused().expect("panel A focused");
                    assert!(state.inner.comp.panels.keyboard_returns.contains_key(&a));
                    let b = state.inner.comp.panels.holders
                        .get(&("headless-0".into(), "left".into()))
                        .and_then(|holder| holder.id)
                        .expect("panel B bound");
                    assert!(!state.inner.comp.panels.keyboard_returns.contains_key(&b));
                    seat::inject::button(state, 0x110, true, 1);
                    seat::inject::button(state, 0x110, false, 2);
                    state.flush_surface_events();
                    assert_eq!(state.inner.comp.focused(), Some(b), "OnDemand click missed panel B");
                    assert_eq!(state.inner.comp.panels.focus_changes.last(), Some(&(Some(b.0), Some(a.0), false)));
                    // Force the buffer loss into the same dispatch as the
                    // click, before panel service can save B's return.
                    let handle = state.inner.comp.registry.get(b).unwrap().handle().clone();
                    state.inner.comp.apply(SurfaceEvent::Buffer { handle, attached: false });
                    policy_host::panel::service(state, std::time::Instant::now());
                    let _ = socket.send(b"j");
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'T' => {
                    use dispatcher::wire::trait_::wire_trait::WireTrait;
                    // Existing inherited-fd fixture: real output layout, including
                    // a duplicate zone to exercise each seat's placement ownership.
                    use drivers::output::base::{
                        CURSOR_PLACEMENT_MUT, Placement, TELEPORT_LAYOUT_MUT, TeleportLayout,
                    };
                    let mut keys: Vec<_> = state
                        .inner
                        .host_space()
                        .state
                        .outputs()
                        .map(world::state::output_key)
                        .collect();
                    keys.sort();
                    assert_eq!(keys.len(), 2);
                    *state.inner.kernel.get_mut(&TELEPORT_LAYOUT_MUT) = TeleportLayout::new(
                        [keys[0].clone(), keys[1].clone(), keys[0].clone()]
                            .into_iter()
                            .enumerate()
                            .map(|(i, key)| Placement {
                                id: i as u64 + 1,
                                key,
                                x: i as f32,
                                y: 0.0,
                                w: 1.0,
                                h: 1.0,
                            })
                            .collect(),
                        false,
                    );
                    *state.inner.kernel.get_mut(&CURSOR_PLACEMENT_MUT) = None;
                    state.inner.comp.injection.agent_placement = None;
                }
                b'H' => {
                    let _ = socket.send(&[seat.borrow().handovers]);
                    return Ok(PostAction::Continue);
                }
                #[cfg(feature = "test-support")]
                b'a' => {
                    // Acknowledge activation only when the panel fixture hooks are available.
                    activate(&seat, state, command[0]);
                    return Ok(PostAction::Continue);
                }
                b'A' | b'Q' => {
                    // Q arms an offscreen timer immediately before activation.
                    if command[0] == b'Q' {
                        state
                            .state
                            .schedule_redraw(protocols::redraw::schedule::RedrawReason::Resume);
                        headless::wire::arm_inactive(state);
                    }
                    activate(&seat, state, command[0]);
                    return Ok(PostAction::Continue);
                }
                b'P' => {
                    native::wire::session::transition(state, false);
                    headless::wire::follow_output(seat.borrow().output.clone());
                    headless::wire::fixture_presentation(state, false);
                }
                b'D' => {
                    *state.inner.kernel.get_mut(&world::state::GPU_BINDING_MUT) = None;
                }
                b'B' => {
                    *state.inner.kernel.get_mut(&world::state::GPU_BINDING_MUT) =
                        seat.borrow().binding.clone();
                    state
                        .state
                        .schedule_redraw(protocols::redraw::schedule::RedrawReason::Rescue);
                }
                b'F' => {
                    super::activation::fixture_watcher_failed(true);
                }
                b'R' => super::activation::fixture_watcher_failed(false),
                _ => return Ok(PostAction::Continue),
            }
            let _ = socket.send(&command[..1]);
            Ok(PostAction::Continue)
        },
    )?;
    Ok(())
}
