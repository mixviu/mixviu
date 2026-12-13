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
        output,
        render_node: render_node.into(),
        reply: socket.try_clone()?,
        binding: None,
        handovers: 0,
        failures: 2,
        retry: Default::default(),
    }));
    state.loop_handle.insert_source(
        Generic::new(socket, Interest::READ, Mode::Level),
        move |_, socket, state| {
            let mut command = [0; 9];
            let Ok(size) = socket.recv(&mut command) else {
                return Ok(PostAction::Continue);
            };
            #[cfg(feature = "test-support")]
            if size == 9 && command[0] == b'M' {
                use seat::inject::{Injected, Rel};
                use smithay::backend::input::InputEvent;
                let dx = i32::from_le_bytes(command[1..5].try_into().unwrap());
                let dy = i32::from_le_bytes(command[5..9].try_into().unwrap());
                scenegraph::state::lifecycle::input::<Injected>(
                    state,
                    &InputEvent::PointerMotion {
                        event: Rel {
                            time: state.inner.start_time.elapsed().as_millis() as u32,
                            dx: f64::from(dx),
                            dy: f64::from(dy),
                        },
                    },
                );
                let _ = socket.send(b"M");
                return Ok(PostAction::Continue);
            }
            if size != 1 {
                return Ok(PostAction::Continue);
            }
            match command[0] {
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
