// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Render-node assembly and the virtual output's renderer contract.

use std::{cell::RefCell, fs::OpenOptions, os::fd::OwnedFd, rc::Rc};

use outputs::render_contract::contract::{DisplayBackend, RenderContract, RendererId};
use smithay::backend::allocator::{Fourcc, dmabuf::Dmabuf, format::FormatSet, gbm::GbmDevice};
use smithay::backend::drm::{DrmNode, NodeType};
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{ImportDma, ImportEgl, Offscreen};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::{EventLoop, LoopHandle, ping::make_ping};
use smithay::reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface};
use smithay::utils::{DeviceFd, Physical, Size, Transform};
use world::state::Loop;

/// The human seat (`seat0`) of a headless viud: no physical input sources,
/// so no pointer and no touch, but the keyboard stays. The primary seat's
/// keyboard is where window focus lives (`comp.window.focus`, focus on map,
/// xdg Activated, `comp.props focus`); without it every focus request reads
/// back unfocused and answers `refused`. Nothing feeds the keyboard: human
/// key injection is still refused `seat_unavailable`, so clients only ever
/// see focus enter and leave on it.
pub fn human_seat_without_sources<D>(seat: &mut smithay::input::Seat<D>)
where
    D: smithay::input::SeatHandler + 'static,
{
    seat.remove_pointer();
    seat.remove_touch();
}

pub struct Options<'a> {
    pub size: Size<i32, Physical>,
    pub scale: f64,
    pub render_node: &'a str,
}

struct Contract {
    output: Output,
    mode: Mode,
    renderer: GlesRenderer,
}

impl DisplayBackend for Contract {
    fn load(&mut self) -> (&Output, &Mode) {
        (&self.output, &self.mode)
    }

    fn bind_display(&mut self, handle: &DisplayHandle) -> FormatSet {
        if let Err(error) = self.renderer.bind_wl_display(handle) {
            warn!("headless: legacy EGL client bridge unavailable: {error}");
            return FormatSet::default();
        }
        self.renderer.dmabuf_formats()
    }
}

impl RenderContract for Contract {
    fn id(&self) -> RendererId {
        RendererId::Gles
    }
    fn bind_display(&mut self, handle: &DisplayHandle) -> FormatSet {
        DisplayBackend::bind_display(self, handle)
    }
    fn supported_formats(&mut self) -> FormatSet {
        self.renderer.egl_context().dmabuf_texture_formats().clone()
    }
    fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        self.renderer.import_dmabuf(buffer, None).is_ok()
    }
    fn early_import(&mut self, _surface: &WlSurface) {}
    fn sync_capable(&self) -> bool {
        false
    }
    fn export_render_fence(&mut self) -> Option<OwnedFd> {
        None
    }
}

pub fn wire(
    state: &mut Loop,
    event_loop: &mut EventLoop<'static, Loop>,
    options: Options<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    install(state, &event_loop.handle(), options, None, None).map(|_| ())
}

/// Install the headless renderer, optionally with a discovered connector's
/// identity and mode. The VT adapter later adopts this renderer and output.
pub fn install(
    state: &mut Loop,
    handle: &LoopHandle<'static, Loop>,
    options: Options<'_>,
    mode_override: Option<Mode>,
    existing_output: Option<Output>,
) -> Result<Output, Box<dyn std::error::Error>> {
    // Test-only injection, read exclusively by this backend. A later settingsd
    // snapshot supersedes it. Real sessions never read this variable.
    if let Some(names) = std::env::var_os("MIX_TEST_VIUD_AGENT_SEAT_ALLOW") {
        let names = names
            .into_string()
            .map_err(|_| "agent-seat test allow list is not UTF-8")?;
        comp_model::agent_seat::install(comp_model::agent_seat::Policy {
            allow: names
                .split(',')
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect(),
            ..Default::default()
        });
    }
    // No DrmDevice, seat, udev or input backend: GBM holds only this render fd.
    let node = DrmNode::from_path(options.render_node).map_err(|error| {
        format!(
            "headless-render-node-invalid: {}: {error}",
            options.render_node
        )
    })?;
    if node.ty() != NodeType::Render {
        return Err("headless-render-node-required: expected a DRM render node, not a primary or control node".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(options.render_node)?;
    let gbm = GbmDevice::new(DeviceFd::from(OwnedFd::from(file)))?;
    let display = unsafe { EGLDisplay::new(gbm) }?;
    let reported = EGLDevice::device_for_display(&display)?
        .try_get_render_node()?
        .and_then(|node| node.dev_path())
        .ok_or("EGL device has no render node")?;
    if std::fs::canonicalize(&reported)? != std::fs::canonicalize(options.render_node)? {
        return Err("EGL device does not match the requested render node".into());
    }
    info!("headless: EGL device = {}", reported.display());
    // Published as soon as the node is validated, before anything that can
    // fail later: the dmabuf advertiser names it as the clients' main device.
    *state
        .inner
        .kernel
        .get_mut(&render_gles::format::registrar::COMPOSITE_NODE_MUT) = Some(node);
    let renderer = render_gles::context::egl::create(&display)?;
    let refresh = match std::env::var("MIX_VIUD_HEADLESS_REFRESH_HZ") {
        Ok(value) => value
            .parse::<i32>()
            .ok()
            .filter(|hz| (30..=60).contains(hz))
            .ok_or("headless-refresh-invalid: MIX_VIUD_HEADLESS_REFRESH_HZ must be 30..=60")?,
        Err(std::env::VarError::NotPresent) => 60,
        Err(_) => {
            return Err(
                "headless-refresh-invalid: MIX_VIUD_HEADLESS_REFRESH_HZ is not UTF-8".into(),
            );
        }
    };
    let mode = mode_override.unwrap_or(Mode {
        size: options.size,
        refresh: refresh * 1000,
    });
    let output = existing_output.unwrap_or_else(|| virtual_output(0));
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(Scale::Fractional(options.scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let mut contract = Contract {
        output: output.clone(),
        mode,
        renderer,
    };
    let display_handle = state.state.output.display_handle.clone();
    let damage_tracker =
        scenegraph::state::lifecycle::initialize(state, &output, &display_handle, &mut contract);
    #[cfg(feature = "test-support")]
    if std::env::var_os("XDG_RUNTIME_DIR")
        .is_some_and(|root| std::path::PathBuf::from(root).join("two-outputs").exists())
    {
        let extra = virtual_output(1);
        extra.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Fractional(options.scale)),
            Some((mode.size.w, 0).into()),
        );
        extra.set_preferred(mode);
        let global = extra.create_global::<dispatcher::state::Dispatch>(&display_handle);
        SECOND_OUTPUT.with(|slot| *slot.borrow_mut() = Some((extra.clone(), global)));
        // Preserve register's initial mapping before the fixture's offset.
        state.inner.map_output_everywhere(&extra, (0, 0).into());
        state
            .inner
            .map_output_everywhere(&extra, (mode.size.w, 0).into());
    }

    // This runs before the event loop serves any client.
    #[cfg(feature = "test-support")]
    if std::env::var_os("XDG_RUNTIME_DIR")
        .is_some_and(|root| std::path::PathBuf::from(root).join("two-panes").exists())
    {
        use world::viewport::state::{Axis, Slot, Viewport};
        let views = state.inner.output_views_mut();
        views.ensure("headless-0");
        views.views_mut("headless-0").root = Viewport::Slots {
            axis: Axis::Vertical,
            slots: (0..2)
                .map(|id| Slot {
                    id,
                    camera: Default::default(),
                    content: None,
                    weight: 1.0,
                })
                .collect(),
        };
    }
    human_seat_without_sources(&mut state.state.seat.seat);
    #[cfg(feature = "test-support")]
    if std::env::var_os(paths::env::test::TEST_RECORD_FIXTURE).is_some() {
        state.state.seat.seat.add_pointer();
    }
    #[cfg(feature = "test-support")]
    if std::env::var_os(paths::env::test::TEST_RECORD_FIXTURE).is_some_and(|root| {
        !std::fs::read_to_string(std::path::Path::new(&root).join("record-input"))
            .is_ok_and(|mode| mode == "seat-devices")
    }) {
        let secondary = virtual_output(1);
        secondary.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Fractional(options.scale)),
            Some((1920, 0).into()),
        );
        secondary.create_global::<dispatcher::state::Dispatch>(&display_handle);
        state
            .inner
            .map_output_everywhere(&secondary, (1920, 0).into());
        let views = state.inner.output_views_mut();
        views.ensure(&world::state::output_key(&secondary));
        views
            .views_mut(&world::state::output_key(&secondary))
            .focus_camera_mut()
            .transform
            .position
            .x = 1920.0;
    }
    state.inner.comp.injection.backend = world::comp::injection::BackendInput::Headless;
    // Both backends start with the agent pointer off, without surface focus.
    let formats = state
        .inner
        .kernel
        .get(&render_gles::format::registrar::FORMATS);
    use render_gles::format::{registrar::Device, role::Role};
    formats.register(
        Device::UNSPECIFIED,
        Role::Sample,
        contract.renderer.dmabuf_formats(),
        "headless renderer",
    );
    formats.absent(Role::ScanoutEgl, "headless: no scanout device");
    formats.absent(Role::Render, "headless: no scanout render format");
    formats.absent(Role::Plane, "headless: no KMS plane");
    model::stats::registry::base::set_compositor_prefers_dmabuf(false);
    frames::scene::gpu::prewarm(state, &mut contract.renderer);
    let targets = [
        Offscreen::<GlesTexture>::create_buffer(
            &mut contract.renderer,
            Fourcc::Abgr8888,
            (mode.size.w, mode.size.h).into(),
        )?,
        Offscreen::<GlesTexture>::create_buffer(
            &mut contract.renderer,
            Fourcc::Abgr8888,
            (mode.size.w, mode.size.h).into(),
        )?,
    ];
    decor::window::initialise(
        decor::ChromeStyle::from_name(&state.inner.preference.chrome_style).unwrap_or_default(),
    );
    let context = Rc::new(RefCell::new(crate::frame::Context::new(
        output.clone(),
        contract.renderer,
        targets,
        damage_tracker,
    )));
    let (ping, source) = make_ping()?;
    let first = ping.clone();
    let source_context = context.clone();
    handle.insert_source(source, move |_, _, state| {
        crate::frame::arm(state, &source_context);
    })?;
    state.state.redraw.set_ping(ping);
    first.ping();
    screencopy::create_global(&state.state.output.display_handle);
    info!(
        "headless: headless-0 {}x{} at scale {} wired",
        mode.size.w, mode.size.h, options.scale
    );
    FALLBACK.with(|slot| *slot.borrow_mut() = Some(context));
    Ok(output)
}

/// Synthetic identities are deterministic per virtual connector.
fn virtual_output(index: usize) -> Output {
    let name = format!("headless-{index}");
    Output::new(
        name.clone(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Mix".into(),
            model: "Headless".into(),
            serial_number: name,
        },
    )
}

/// Deterministic source-order fixture: leave protocol/Bus dispatch and drawing
/// live while holding lifecycle observation between explicit hide and destroy.
/// Compiled out of ordinary builds and restricted to our headless context.
#[cfg(feature = "test-support")]
pub fn test_lifecycle_paused() -> bool {
    if FALLBACK.with(|slot| slot.borrow().is_some())
        && let Some(root) = std::env::var_os("XDG_RUNTIME_DIR")
    {
        let root = std::path::PathBuf::from(root);
        if root
            .join(format!("pause-lifecycle-{}", std::process::id()))
            .exists()
        {
            std::fs::write(
                root.join(format!("pause-lifecycle-{}.ack", std::process::id())),
                b"paused",
            )
            .unwrap();
            return true;
        }
    }
    false
}

#[cfg(test)]
mod identity_tests {
    #[test]
    fn virtual_outputs_have_distinct_stable_serials() {
        let a = super::virtual_output(0);
        let b = super::virtual_output(1);
        assert_eq!(a.physical_properties().serial_number, "headless-0");
        assert_eq!(b.physical_properties().serial_number, "headless-1");
        assert_ne!(world::state::output_key(&a), world::state::output_key(&b));
        assert_ne!(
            world::state::output_preference_key(&a),
            world::state::output_preference_key(&b)
        );
    }
}

thread_local! {
    static FALLBACK: RefCell<Option<Rc<RefCell<crate::frame::Context>>>> = const { RefCell::new(None) };
    #[cfg(feature = "test-support")]
    static SECOND_OUTPUT: RefCell<Option<(Output, smithay::reexports::wayland_server::backend::GlobalId)>> = const { RefCell::new(None) };
}

/// Wake the same damage-driven renderer used by the headless backend.
pub fn arm_inactive(state: &mut Loop) -> bool {
    FALLBACK.with(|slot| {
        let slot = slot.borrow();
        let Some(context) = slot.as_ref() else {
            return false;
        };
        crate::frame::arm(state, context);
        true
    })
}

pub fn available() -> bool {
    FALLBACK.with(|slot| slot.borrow().is_some())
}

/// Test control: reproduce an already-ready frame source running after
/// Wayland dispatch but before the loop's protocol drain.
#[cfg(feature = "test-support")]
#[doc(hidden)]
fn fixture_pre_drain_frame(state: &mut Loop) {
    FALLBACK.with(|slot| {
        let slot = slot.borrow();
        let context = slot
            .as_ref()
            .expect("pre-drain fixture needs a headless context");
        crate::frame::draw(state, &mut context.borrow_mut());
        eprintln!("HEADLESS_TEST_PRE_DRAIN_FRAME fired");
    });
}

/// Compiles to a no-op without the explicit test-support feature. Keeping the
/// gate here lets Cargo's test feature unification enable the workspace fixture
/// without putting an environment lookup in the shipped compositor.
#[doc(hidden)]
#[inline]
pub fn test_pre_drain_frame(_state: &mut Loop) {
    #[cfg(feature = "test-support")]
    fixture_fullscreen_gap(_state);
    #[cfg(feature = "test-support")]
    if std::env::var_os(paths::env::test::TEST_PRE_DRAIN_FRAME).is_some() {
        fixture_pre_drain_frame(_state);
    }
}

/// Extend the existing two-output process fixture without a new worker
/// prerequisite. This retires only its synthetic secondary output, using the
/// same Space/global/producer teardown as native hotplug. No focus policy.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn fixture_remove_second_output(state: &mut Loop) {
    if !FALLBACK.with(|slot| slot.borrow().is_some()) {
        return;
    }
    let Some(root) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return;
    };
    let marker = std::path::PathBuf::from(root).join("remove-second-output");
    if !marker.is_file() {
        return;
    }
    let _ = std::fs::remove_file(marker);
    SECOND_OUTPUT.with(|slot| {
        if let Some((output, global)) = slot.borrow_mut().take() {
            let key = world::state::output_key(&output);
            state.state.redraw.remove(&key);
            protocols::tearing::liveness::remove(&key);
            state.inner.unmap_output_everywhere(&output);
            state
                .state
                .output
                .display_handle
                .remove_global::<dispatcher::state::Dispatch>(global);
            graphics::bridge::publish::retire::retire_output(&key);
            state
                .state
                .schedule_redraw(protocols::redraw::schedule::RedrawReason::Output);
        }
    });
}

/// The harness parses the ack as soon as the file exists, so it must appear
/// whole: write beside it, then rename into place.
#[cfg(feature = "test-support")]
fn put_ack(path: &std::path::Path, reply: &serde_json::Value) {
    let staged = path.with_extension("ack-staged");
    std::fs::write(&staged, serde_json::to_vec(reply).unwrap()).unwrap();
    std::fs::rename(&staged, path.with_extension("ack")).unwrap();
}

/// An atomic output outage at a fullscreen request, using real Space mapping
/// and the Loop entry point. Restore the output before any frame can run;
/// the ordinary main-loop fullscreen service, not this fixture, must retry.
#[cfg(feature = "test-support")]
fn fixture_fullscreen_gap(state: &mut Loop) {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    use world::window::interface::record::window::LoopWindow;
    let Some(root) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return;
    };
    let path =
        std::path::PathBuf::from(root).join(format!("fullscreen-gap-{}", std::process::id()));
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    std::fs::remove_file(&path).unwrap();
    let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = request["id"].as_u64().unwrap();
    let window = state
        .inner
        .all_world_spaces()
        .iter()
        .flat_map(|space| space.state.elements())
        .find(|window| {
            window
                .uuid()
                .and_then(|uuid| state.inner.comp.registry.id_for_uuid(uuid))
                .is_some_and(|record| record.0 == id)
        })
        .unwrap()
        .clone();
    if let Some(activated) = request["outline_activation"].as_bool() {
        // Deliberately disagree with primary keyboard focus. This fixture
        // proves chrome never treats a client protocol hint as authority.
        window.set_activated(activated);
        protocols::window::shell::send_pending(&window);
        put_ack(&path, &serde_json::json!({}));
        return;
    }
    if request["observe"] == true
        || request["activate"] == true
        || request["client_fullscreen"] == true
        || request["effects"] == true
    {
        let before: Vec<_> = state
            .inner
            .space_state()
            .state
            .elements()
            .map(|w| w.uuid())
            .collect();
        use dispatcher::wire::trait_::surface_event::{SurfaceEvent, SurfaceHandle, WindowRequest};
        if request["activate"] == true {
            state.inner.comp.apply(SurfaceEvent::Request {
                handle: SurfaceHandle::of_window(&window).unwrap(),
                request: WindowRequest::Activate,
            });
            policy_host::control::apply_client_requests(state);
        }
        if request["client_fullscreen"] == true {
            // Both XWM and xdg handlers queue this exact deferred request.
            state
                .state
                .deferred
                .push(dispatcher::state::deferred::Deferred::WindowFullscreen {
                    window: protocols::window::find::Shell::Xdg(window.toplevel().unwrap().clone()),
                    on: true,
                });
        }
        if request["effects"] == true {
            let id = state
                .inner
                .comp
                .registry
                .surface_rows()
                .find(|row| row.id().0 == id)
                .unwrap()
                .id();
            let effects = if request["focus_raise"] == true {
                vec![
                    policy::effect::Effect::Focus(id),
                    policy::effect::Effect::Raise(id),
                ]
            } else {
                vec![policy::effect::Effect::RequestWindowState {
                    id,
                    state: comp_model::request::WindowState::Fullscreen,
                    enabled: true,
                    output: None,
                }]
            };
            policy_host::control::execute_from(
                state,
                effects,
                dispatcher::wire::trait_::wire_trait::ActivationOrigin::Foreign,
            );
        }
        let focused = state
            .state
            .seat
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus());
        let target_focused = protocols::window::ident::surface(&window) == focused;
        put_ack(
            &path,
            &serde_json::json!({"target_focused":target_focused,
                "fullscreen_edge": state.state.seat.fullscreen_edge,
                "cover_allowed": protocols::window::ident::surface(&window)
                    .is_some_and(|surface| protocols::window::ident::fullscreen_cover_allowed(&surface)),
                "stack_unchanged": before == state.inner.space_state().state.elements().map(|w| w.uuid()).collect::<Vec<_>>() }),
        );
        return;
    }
    let owner = state.inner.world_of_window(&window).unwrap();
    let space = &state.inner.space_of_mut(owner).state;
    let outputs: Vec<_> = space
        .outputs()
        .map(|output| (output.clone(), space.output_geometry(output).unwrap().loc))
        .collect();
    for (output, _) in &outputs {
        state.inner.space_of_mut(owner).state.unmap_output(output);
    }
    world::window::interface::draw::fullscreen::fullscreen_set(state, window.clone(), true);
    let deferred = serde_json::json!({
        "fullscreen": window.is_fullscreen(),
        "fullscreen_pending": world::window::interface::draw::fullscreen::pending(&window),
        "protocol_fullscreen": protocols::window::ident::states(&window).fullscreen,
    });
    if request["unset"] == true {
        world::window::interface::draw::fullscreen::fullscreen_set(state, window, false);
    } else if request["bus_unset"] == true {
        let generation = state
            .inner
            .comp
            .registry
            .surface_rows()
            .find(|row| row.id().0 == id)
            .unwrap()
            .generation();
        let comp_model::request::WindowCommand::Op(op) = comp_model::request::parse_window_command(
            "comp.window.unfullscreen",
            &serde_json::json!({"id":id,"generation":generation}),
        )
        .unwrap() else {
            unreachable!()
        };
        policy_host::control::window(state, &op).unwrap();
    }
    for (output, loc) in &outputs {
        state
            .inner
            .space_of_mut(owner)
            .state
            .map_output(output, *loc);
    }
    put_ack(&path, &deferred);
}

/// Reserve the installed renderer for inactive VT frames only.
pub fn vt_session(state: &mut Loop) {
    state.state.seat.seat.add_pointer();
    state.state.seat.seat.add_touch();
    state.inner.comp.injection.backend = world::comp::injection::BackendInput::Session;
    FALLBACK.with(|slot| {
        if let Some(context) = slot.borrow().as_ref() {
            context.borrow_mut().vt_session = true;
        }
    });
}

/// Transfer the render-node renderer into the KMS manager, preserving EGL
/// context identity for UI textures, imports and recording registries.
pub fn take_renderer() -> Option<GlesRenderer> {
    FALLBACK.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|ctx| ctx.borrow_mut().renderer.take())
    })
}

/// Keep the offscreen desk on the primary output after native hotplug/mode work.
pub fn follow_output(output: Output) {
    FALLBACK.with(|slot| {
        if let Some(context) = slot.borrow().as_ref() {
            context.borrow_mut().follow(output);
        }
    });
}

/// Fake-seat harness only: retire the real offscreen timer on activation,
/// then stand in for KMS presentation without opening a primary DRM device.
#[doc(hidden)]
pub fn fixture_presentation(state: &mut Loop, active: bool) {
    if active {
        arm_inactive(state);
    }
    FALLBACK.with(|slot| {
        if let Some(context) = slot.borrow().as_ref() {
            context.borrow_mut().vt_session = !active;
        }
    });
    state
        .state
        .schedule_redraw(protocols::redraw::schedule::RedrawReason::Resume);
}
