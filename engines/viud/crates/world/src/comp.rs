// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The comp policy state the host owns: the all-role surface registry, fed by
//! `WireTrait::surface_event`.
//!
//! Map rule, per role (the policy's semantics on the engine's lifecycle):
//! - a toplevel or X11 window maps when it is PLACED (the frame hook's initial
//!   map, an X11 readmit, an X11 window tracked as a popup) and, once placed,
//!   follows its buffer: a null attach unmaps it, a buffer maps it again;
//! - every other role (popup, layer, subsurface, IME popup, drag icon) maps
//!   and unmaps with its buffer.
//!
//! A role object destroyed while its surface lives on goes dormant; the
//! surface's (or X window's) destruction removes the record.
//!
//! Workspaces: the model lives here, on ONE world.
//! A window that maps is stamped on the current workspace (rule 2); a
//! window that carries a workspace and is minimised or off the current one is
//! HIDDEN ([`CompState::hidden`]), which the draw reads through
//! `DrawWindow::visible`: no draw, no frame callbacks, no presentation, no
//! pointer hits.

pub mod animation;
pub mod animation_geometry;
pub mod band;
pub mod bindings;
pub mod blank;
pub mod causes;
pub mod clock;
pub mod closed_places;
pub mod corners;
pub mod expected;
mod focus_return;
pub mod fullscreen;
pub mod geometry;
pub mod injection;
pub(crate) mod input_geometry;
pub mod latch;
pub mod lifecycle_motion;
pub mod occlusion;
pub mod output_scale;
pub mod panels;
pub mod placement;
pub mod placement_menu;
pub mod presentation;
pub mod recording;
pub mod region;
pub mod scenes;
pub mod session_lock;
pub mod snap;
mod tile_layout;
pub mod tiling;
pub mod usable;
pub mod visibility;
pub mod x11_place;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use dispatcher::wire::trait_::surface_event::{
    InteractiveOp, InteractiveSource, SurfaceEvent, SurfaceHandle, WindowRequest,
};
pub use placement::{Placement, TileSlot, TileSplit};
use policy::workspaces::{DefaultOutput, WorkspaceState};
use serde_json::{Value, json};
use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use surfaces::{Registry, StackBand, SurfaceId, SurfaceRecord, SurfaceRole};

use crate::window::interface::record::window::LoopWindow;

/// The workspace a fresh `CompState` is on (the default: workspace 1 of
/// 4). Live code reads [`CompState::current_workspace`].
pub const CURRENT_WORKSPACE: u32 = 1;
const MAX_SAVED_TILE_SPLITS: usize = 256;

#[cfg(test)]
mod placement_marker_tests {
    use super::*;

    #[test]
    fn placement_and_x11_readmit_do_not_require_usable_area_tracking() {
        use smithay::xwayland::{X11Surface, xwm::Atoms};
        use std::sync::{Weak, atomic::AtomicBool};

        // SAFETY: the generated atom table contains only u32 atom fields.
        let atoms: Atoms = unsafe { std::mem::zeroed() };
        let x11 = X11Surface::new(
            None,
            1,
            false,
            Weak::new(),
            atoms,
            None,
            Rectangle::new((0, 0).into(), (100, 100).into()),
            Arc::new(AtomicBool::new(false)),
        );
        let handle = SurfaceHandle::x11(&x11);
        for readmit in [false, true] {
            let mut comp = CompState::default();
            if readmit {
                comp.readmit(handle.clone(), false, uuid::Uuid::from_u128(1), None);
            } else {
                comp.apply(SurfaceEvent::RoleTaken {
                    handle: handle.clone(),
                    role: SurfaceRole::X11 {
                        override_redirect: false,
                    },
                    parent: None,
                });
                let id = comp.registry.id_for_handle(&handle).unwrap();
                assert!(!comp.initially_placed(id));
                comp.apply(SurfaceEvent::Placed(handle.clone()));
            }
            let id = comp.registry.id_for_handle(&handle).unwrap();
            assert!(comp.initially_placed(id));
            assert!(
                comp.placed_ids().is_empty(),
                "floating placement has no usable-area rule"
            );
            comp.apply(SurfaceEvent::Buffer {
                handle: handle.clone(),
                attached: false,
            });
            assert!(
                comp.initially_placed(id),
                "a later null buffer does not undo placement"
            );
            comp.apply(SurfaceEvent::Dormant(handle.clone()));
            assert!(
                !comp.initially_placed(id),
                "retiring the role clears placement"
            );
        }
    }
}

/// Deferred lifecycle work must not revive a withdrawn, dead or re-roled window.
pub fn window_is_live(
    comp: &CompState,
    space: &smithay::desktop::Space<smithay::desktop::Window>,
    window: &smithay::desktop::Window,
) -> bool {
    use smithay::utils::IsAlive;
    if !window.alive() || space.element_location(window).is_none() {
        return false;
    }
    let Some(handle) = SurfaceHandle::of_window(window) else {
        return false;
    };
    let Some(record) = comp
        .registry
        .id_for_handle(&handle)
        .and_then(|id| comp.registry.get(id))
    else {
        return false;
    };
    if let Some(x11) = window.x11_surface() {
        return record.role()
            == SurfaceRole::X11 {
                override_redirect: x11.is_override_redirect(),
            };
    }
    record.role() == SurfaceRole::Toplevel && window.toplevel().is_some()
}

/// Fresh Bus/capture resolution must search past retired Windows sharing the
/// current registry handle, rather than letting the first dead match hide it.
pub fn window_for_handle<'a>(
    comp: &CompState,
    spaces: impl IntoIterator<Item = &'a protocols::space::state::SpaceState>,
    handle: &SurfaceHandle,
) -> Option<smithay::desktop::Window> {
    spaces.into_iter().find_map(|space| {
        space
            .state
            .elements()
            .find(|window| {
                SurfaceHandle::of_window(window).as_ref() == Some(handle)
                    && window_is_live(comp, &space.state, window)
            })
            .cloned()
    })
}

/// Resolve the owning Space before checking lifecycle or geometry liveness.
/// Membership in the current spawn-target Space is never a liveness test.
pub fn live_window_space<'a>(
    comp: &CompState,
    spaces: impl IntoIterator<Item = &'a protocols::space::state::SpaceState>,
    window: &smithay::desktop::Window,
) -> Option<&'a protocols::space::state::SpaceState> {
    let owner = spaces
        .into_iter()
        .find(|space| space.state.element_location(window).is_some())?;
    window_is_live(comp, &owner.state, window).then_some(owner)
}

/// The name of an ordinary mapped window's app for the close-save policy.
pub fn ordinary_app(record: &SurfaceRecord<SurfaceHandle>) -> Option<String> {
    if !record.is_window_row()
        || record.band() != StackBand::Normal
        || record.parent().is_some()
        || record.transient_for().is_some()
    {
        return None;
    }
    record
        .app_id()
        .filter(|id| !id.is_empty())
        .map(|id| config::app_id::canonical(id))
}

/// Prefer the logical slot to the caller's live or last drawn client size.
/// At close, the last drawn bounds choose the output: the live ones are empty
/// after a null buffer, and lose the window inset once the toplevel is gone.
pub fn place_row(
    comp: &CompState,
    record: &SurfaceRecord<SurfaceHandle>,
    window: &Window,
    space: &protocols::space::state::SpaceState,
    size: Size<i32, Logical>,
    app_id: &str,
    drawn_bounds: Option<Rectangle<i32, Logical>>,
) -> Value {
    let location = space.state.element_location(window).unwrap_or_default();
    let placement = comp.placement(record.id());
    let saved = placement
        .constrained()
        .then(|| comp.float_snapshot(record.id()))
        .flatten();
    let output = placement
        .output()
        .map(str::to_owned)
        .or_else(|| saved.as_ref().map(|g| g.output.clone()))
        .or_else(|| {
            let bbox = drawn_bounds.or_else(|| space.state.element_bbox(window))?;
            geometry::stable_output(&space.state, bbox).map(|o| o.name())
        });
    let geometry = if placement.constrained() {
        saved
            .filter(|g| g.w > 0 && g.h > 0)
            .map(|g| json!({"x":g.x,"y":g.y,"w":g.w,"h":g.h}))
    } else {
        // An automatic slot follows client geometry. At close only the caller
        // still has that geometry, including any inset from the buffer edge.
        let size = crate::camera::transform::translate::slot::decided_size(window)
            .filter(|s| s.w > 0 && s.h > 0)
            .unwrap_or(size);
        let (location, size) = window.fullscreen().map_or((location, size), |restore| {
            (restore.restore_loc, restore.restore_size)
        });
        (size.w > 0 && size.h > 0)
            .then(|| json!({"x":location.x,"y":location.y,"w":size.w,"h":size.h}))
    };
    let (kind, slot) = match placement {
        Placement::Floating => ("floating", None),
        Placement::Maximized { .. } => ("maximized", None),
        Placement::Tiled { slot, .. } => ("tiled", Some(slot.name())),
    };
    let mut row = json!({
        "keep_above": record.keep_above(),
        "all_workspaces": record.all_workspaces(),
        "app_id": app_id,
        "workspace": record.workspace(),
        "placement": kind,
        "slot": slot,
        "float_geometry": geometry,
        "output": output,
    });
    // Rules and app preferences have their own storage. Keep a personal choice
    // even when the compositor is currently drawing no title bar.
    if let Some(show) = decor::title_bar::choices(window).person {
        row["title_bar"] = json!(show);
    }
    row
}

/// Renderer surface state is committed protocol state; this imports no pixels.
/// An X11 map can precede association with a Wayland buffer.
pub fn initial_map_is_live(
    comp: &CompState,
    space: &smithay::desktop::Space<smithay::desktop::Window>,
    window: &smithay::desktop::Window,
) -> bool {
    window_is_live(comp, space, window)
        && (window.x11_surface().is_some()
            || window.toplevel().is_some_and(|toplevel| {
                smithay::backend::renderer::utils::with_renderer_surface_state(
                    toplevel.wl_surface(),
                    |state| state.buffer().is_some(),
                )
                .unwrap_or(false)
            }))
}

/// The last floating geometry, saved only when leaving Floating.
#[derive(Clone, Debug, PartialEq)]
pub struct FloatGeometry {
    pub location: Point<i32, Logical>,
    pub size: Size<i32, Logical>,
    /// Output the floating geometry was saved on; never the placement target.
    pub output: String,
    /// That output's usable area when the geometry was saved: what the
    /// location was placed against. `None` when that was never known.
    pub usable: Option<Rectangle<i32, Logical>>,
}

/// An interactive move/resize in progress: what
/// the grab reported, and the window geometry when it began (filled in by the
/// host on its first pass).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Interactive {
    pub id: SurfaceId,
    /// 0 = move; else the `xdg_toplevel.resize_edge` bits.
    pub edges: u32,
    pub source: InteractiveSource,
    pub delta: (f64, f64),
    pub start: Option<(Point<i32, Logical>, Size<i32, Logical>)>,
    /// Immutable dispatcher pointer position at grab start, in Space coordinates.
    pub pointer_start: Point<f64, Logical>,
    /// Fraction of the starting frame under the pointer (host-owned).
    pub anchor: Option<(f64, f64)>,
    /// A new delta the host has not applied yet.
    pub updated: bool,
    pub ended: bool,
    pub cancelled: bool,
    /// The last size a resize configured.
    pub last_size: Option<Size<i32, Logical>>,
}

/// What an output's generation is taken from: `(x, y, width, height)` in the
/// host Space, the mode's `(width, height)`, and the scale.
pub type OutputSignature = (i32, i32, i32, i32, i32, i32, f64);

/// One output's generation and the signature it was taken from (`None` once
/// the output is gone, so its return is a new generation).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OutputGeneration {
    pub generation: u64,
    pub signature: Option<OutputSignature>,
}

#[derive(Default)]
pub struct CompState {
    pub expected: expected::Pending,
    /// When `comp.windows.snapshot` last saved the window places.
    pub places_saved: Option<std::time::Instant>,
    /// Rows captured before close events retire their registry records.
    pub closed_places: closed_places::ClosedPlaces,
    expected_workspaces: HashMap<SurfaceId, u32>,
    /// Scene or committed client input shape changed. Retained through grabs,
    /// output loss and parked frames; drained by the owning seat path.
    input_geometry_dirty: bool,
    pub registry: Registry<SurfaceHandle>,
    pub visuals: HashMap<SurfaceId, (u64, comp_model::request::VisualAttributes)>,
    /// The workspace model (count, current per output).
    pub workspaces: WorkspaceState,
    /// The default output (the single-output rule), refreshed from the
    /// host Space before each Bus pass (`policy_host::refresh_default_output`).
    pub default_output: Option<DefaultOutput>,
    /// Commits with a buffer, per surface (one per drain that saw one): the
    /// comparator's frame-callback oracle (a frame-driven client stops
    /// committing when it gets no callbacks).
    commits: HashMap<SurfaceId, u64>,
    /// Minimised windows, oldest first: `comp.window.restore {}` pops the
    /// current workspace's most recent, else the global one (rule 8).
    minimize_lifo: Vec<SurfaceId>,
    /// Non-floating placements. Absence is Floating, independent of saved geometry.
    placements: HashMap<SurfaceId, (Placement, smithay::desktop::Window)>,
    float_geometries: HashMap<SurfaceId, FloatGeometry>,
    tile_specs: BTreeMap<(String, u32), comp_model::tiling::SplitSpec>,
    tile_clients: BTreeMap<(String, u32), tile_layout::ClientLayout>,
    tile_client_revision: Option<(u64, u32)>,
    tile_inputs: HashMap<SurfaceId, tile_layout::TileInput>,
    tile_views: BTreeMap<(String, u32), serde_json::Value>,
    /// `window.gaps`: pixels between adjacent tiles (none at the screen edge).
    tile_gap: u32,
    pub snap_zones: snap::Zones,
    placement_events: std::cell::RefCell<Vec<comp_model::observation::ObservationRecord>>,
    window_menu: Option<placement_menu::Target>,
    window_menu_escape: bool,
    /// An explicit X11 lower must reconcile pointer-induced raises too.
    pub x11_restack_pending: bool,
    /// Client window-state requests (xdg / X11), for the host's policy.
    requests: Vec<(SurfaceId, WindowRequest)>,
    /// `_NET_CURRENT_DESKTOP` root requests, 0-based.
    desktop_requests: Vec<u32>,
    /// The interactive move/resize in progress, if any.
    pub interactive: Option<Interactive>,
    pub drag: Option<tiling::Drag>,
    pub clock: clock::Clock,
    pub tiling: comp_model::tiling::TilingConfig,
    /// Escape's release remains consumed after the move has ended.
    pub drag_escape: Option<u32>,
    /// Hot corners: the detector, the owned presses and the topics they
    /// earned.
    pub corners: corners::Corners,
    /// Bus-injected input: the `input_seq` mint, the injected holds per seat,
    /// the agent pointer.
    pub injection: injection::Injection,
    /// Quoin's panel holders.
    pub panels: panels::Panels,
    /// Each output's usable area (host Space, logical), by output name: what
    /// layer-shell exclusive zones leave.
    /// Refreshed every Bus pass; maximise and new-window placement use it.
    pub usable: BTreeMap<String, Rectangle<i32, Logical>>,
    /// Usable bounds before a hidden or grabbed float lost title-bar access to
    /// a bar that docked meanwhile. A restore record made for that window
    /// takes the wait over (`geometry::restore_bounds`).
    deferred_titlebars: HashMap<SurfaceId, (String, Rectangle<i32, Logical>)>,
    /// What docked Mix Scenes panels reserve, by output name: taken out of
    /// the usable area after the layer zones. Set by the scene host's owner
    /// each pass; absent is nothing reserved.
    pub reserved: BTreeMap<String, usable::Reserved>,
    /// The Mix Scenes surfaces viud draws itself, as comp.props rows.
    pub scenes: scenes::SceneSurfaces,
    /// Each output's generation, by output name: bumped
    /// when its mode, size, scale or position changes, or when it comes back
    /// after removal. `{output, generation}` freshness rides on it (the region
    /// reply's `output_generation`).
    pub output_generations: BTreeMap<String, OutputGeneration>,
    /// The pointer was put at the first output's centre (`camera::pin::
    /// centre_pointer_once`), once.
    pub pointer_placed: bool,
    /// `comp.region.select`: the run holding the seat.
    pub region: region::Region,
    /// The key bindings on the human keyboard.
    pub bindings: bindings::Bindings,
    /// The session lock's policy state.
    pub lock: session_lock::LockPolicy,
    pub blank: blank::BlankPolicy,
    /// Presentation statistics.
    pub presentation: presentation::Presentation,
    /// The `props.changed` cause per source.
    pub causes: causes::Causes,
    /// The output each fullscreen was asked for.
    pub fullscreen: fullscreen::FullscreenOutputs,
    /// The exclusive-keyboard latch.
    pub latch: latch::Latch,
    /// The X11 cascade counter.
    pub x11_cascade: u32,
    /// Windows placed since their current role was taken.
    placed: HashSet<SurfaceId>,
    /// Layer surfaces that named their output (`layer.binding: explicit`).
    layer_explicit: HashSet<SurfaceHandle>,
    /// The record holding the primary seat's keyboard focus.
    focused: Option<SurfaceId>,
    focus_return: focus_return::Return,
    /// Bumped by every event applied (a commit's buffer state included): the
    /// Bus edge pass runs only when it moved.
    revision: u64,
    /// Bumped only when registry content (a role, the mapped/focused bits,
    /// names, a uuid, a layer binding) actually changed: the `viud.truth`
    /// revision, which stays put while a client merely redraws.
    content: u64,
}

impl CompState {
    pub fn apply(&mut self, event: SurfaceEvent) {
        // Input authority is private bookkeeping, not an observable model edit.
        if !matches!(
            &event,
            SurfaceEvent::InputDelivered { .. }
                | SurfaceEvent::InputRouted(_)
                | SurfaceEvent::LockFocus(_)
        ) {
            self.revision = self.revision.wrapping_add(1);
        }
        let guarded_focus = matches!(&event, SurfaceEvent::GuardedFocus(_));
        match event {
            SurfaceEvent::LockFocus(handle) => {
                self.lock.prior_window = handle.and_then(|handle| {
                    let id = self.registry.id_for_handle(&handle)?;
                    let role = self.registry.get(id)?.role();
                    if role != SurfaceRole::Popup && !role.managed_toplevel() {
                        return None;
                    }
                    self.window_of(id)
                });
            }
            SurfaceEvent::InputRouted(serial) => panels::note_protocol_input(self, serial),
            // Private input bookkeeping deliberately does not bump scene revision.
            SurfaceEvent::InputDelivered { surface, serial } => {
                panels::note_delivery(self, &surface, serial)
            }
            SurfaceEvent::RoleTaken {
                handle,
                role,
                parent,
            } => {
                let parent = parent.and_then(|parent| self.registry.id_for_handle(&parent));
                // take_role replaces the old role and its transient parent.
                if let Some(id) = self.registry.id_for_handle(&handle)
                    && role != SurfaceRole::Dormant
                {
                    self.losing_window(id);
                }
                match self.registry.take_role(handle, role, parent) {
                    Ok((id, _)) => {
                        self.end_panel_authority(id);
                        self.touched();
                        self.placed.remove(&id);
                        self.presentation.forget(id);
                        // A new role starts unminimised and unmaximised.
                        self.minimize_lifo.retain(|entry| *entry != id);
                        self.clear_placement(id);
                        self.float_geometries.remove(&id);
                        self.visuals.remove(&id);
                        if self.focused == Some(id) {
                            self.focused = None;
                        }
                    }
                    Err(error) => warn!("comp registry: role {role:?} refused: {error:?}"),
                }
            }
            SurfaceEvent::Dormant(handle) => {
                self.fullscreen.cancel_handle(&handle);
                // The chrome's seat state (hover, armed button, double-click).
                decor::seat::forget_handle(&handle);
                if let Some(id) = self.registry.id_for_handle(&handle) {
                    self.forget(id);
                    match self.registry.go_dormant(id) {
                        Ok(Some(_)) => self.touched(),
                        Ok(None) => {}
                        Err(error) => warn!("comp registry: dormant {id:?}: {error:?}"),
                    }
                }
            }
            SurfaceEvent::Destroyed(handle) => {
                self.fullscreen.cancel_handle(&handle);
                decor::seat::forget_handle(&handle);
                if let Some(id) = self.registry.id_for_handle(&handle) {
                    self.forget(id);
                    self.forget_latch(id);
                    self.commits.remove(&id);
                    self.registry.destroy(id);
                    self.touched();
                }
                self.layer_explicit.remove(&handle);
            }
            SurfaceEvent::Buffer { handle, attached } => {
                if !attached {
                    self.fullscreen.cancel_handle(&handle);
                }
                let Some(id) = self.registry.id_for_handle(&handle) else {
                    return;
                };
                if attached {
                    let seq = {
                        let count = self.commits.entry(id).or_default();
                        *count += 1;
                        *count
                    };
                    let window = self.window_of(id);
                    self.presentation.published(id, window, seq);
                    tile_layout::on_buffer(self, id);
                }
                let Some(role) = self.registry.get(id).map(|record| record.role()) else {
                    return;
                };
                let mapped = match role {
                    SurfaceRole::Dormant => return,
                    SurfaceRole::Toplevel | SurfaceRole::X11 { .. } => {
                        if attached && !self.placed.contains(&id) {
                            return;
                        }
                        attached
                    }
                    _ => attached,
                };
                if self.set_mapped(id, mapped) {
                    self.touched();
                    self.causes.note_window(
                        id.0,
                        if mapped {
                            "wayland.map"
                        } else {
                            "wayland.unmap"
                        },
                    );
                }
            }
            SurfaceEvent::Placed(handle) => {
                if let Some(id) = self.registry.id_for_handle(&handle) {
                    let newly = self.placed.insert(id);
                    if self.set_mapped(id, true) || newly {
                        self.touched();
                        self.causes.note_window(id.0, "wayland.map");
                    }
                }
            }
            SurfaceEvent::Names {
                handle,
                title,
                app_id,
            } => {
                if let Some(id) = self.registry.id_for_handle(&handle) {
                    let title: Option<Arc<str>> = title.map(Arc::from);
                    let app_id: Option<Arc<str>> = app_id.map(Arc::from);
                    let same = self.registry.get(id).is_some_and(|record| {
                        record.title() == title.as_ref() && record.app_id() == app_id.as_ref()
                    });
                    if !same {
                        let _ = self.registry.set_title(id, title);
                        let _ = self.registry.set_app_id(id, app_id);
                        self.touched();
                        self.causes.note_window(id.0, "wayland.map");
                    }
                }
            }
            SurfaceEvent::Focus(handle) | SurfaceEvent::GuardedFocus(handle) => {
                let next = handle.and_then(|handle| self.registry.id_for_handle(&handle));
                if next == self.focused {
                    return;
                }
                self.keyboard_moved(next, guarded_focus);
                self.touched();
                self.causes.note("focus", "wayland.focus");
                for id in [next, self.focused].into_iter().flatten() {
                    self.causes.note_window(id.0, "wayland.focus");
                }
                if !self.panels.is_empty() {
                    let change = (next.map(|id| id.0), self.focused.map(|id| id.0));
                    if guarded_focus && let Some(from) = self.focused {
                        self.panels.protected_returns.insert(from);
                    }
                    if let Some(to) = next {
                        self.panels.protected_returns.remove(&to);
                    }
                    self.panels
                        .focus_changes
                        .push((change.0, change.1, guarded_focus));
                    self.panels.last_focus_change = Some(change);
                }
                if let Some(previous) = self.focused.take() {
                    let _ = self.registry.set_focused(previous, false);
                }
                if let Some(next) = next
                    && self.registry.set_focused(next, true).is_ok()
                {
                    self.focused = Some(next);
                }
            }
            SurfaceEvent::Request { handle, request } => {
                if let Some(id) = self.registry.id_for_handle(&handle) {
                    self.requests.push((id, request));
                } else if matches!(request, WindowRequest::TokenActivation { .. }) {
                    protocols::xdg::activation::request::refused("unmapped");
                } else if matches!(request, WindowRequest::Menu(_)) {
                    logging::info!("xdg window menu refused: surface is unregistered");
                }
            }
            SurfaceEvent::CurrentDesktop(desktop) => self.desktop_requests.push(desktop),
            SurfaceEvent::TransientFor { handle, owner } => {
                if let Some(id) = self.registry.id_for_handle(&handle)
                    && self.registry.set_transient_for(id, owner) == Ok(true)
                {
                    self.revision = self.revision.wrapping_add(1);
                    self.mark_input_geometry_dirty();
                }
            }
            SurfaceEvent::LayerAck { handle, serial } => {
                if !self.panels.is_empty()
                    && let Some(id) = self.registry.id_for_handle(&handle)
                {
                    self.panels.layer_acks.push((id, serial));
                }
            }
            SurfaceEvent::Interactive { handle, op } => {
                let Some(id) = self.registry.id_for_handle(&handle) else {
                    return;
                };
                match op {
                    InteractiveOp::Begin {
                        edges,
                        pointer,
                        source,
                    } => {
                        self.drag = (edges == 0).then(|| {
                            tiling::Drag::new(self.placement(id), self.float_geometry(id))
                        });
                        logging::debug!(id = id.0, edges, "interactive grab started");
                        self.interactive = Some(Interactive {
                            id,
                            edges,
                            source,
                            delta: (0.0, 0.0),
                            start: None,
                            pointer_start: pointer,
                            anchor: None,
                            updated: false,
                            ended: false,
                            cancelled: false,
                            last_size: None,
                        });
                    }
                    InteractiveOp::Update { dx, dy } => {
                        logging::trace!(id = id.0, dx, dy, "interactive grab moved");
                        if let Some(grab) = self.interactive.as_mut().filter(|grab| grab.id == id) {
                            grab.delta = (dx, dy);
                            grab.updated = true;
                        }
                    }
                    InteractiveOp::End => {
                        if let Some(grab) = self.interactive.as_mut().filter(|grab| grab.id == id) {
                            if !grab.ended {
                                logging::debug!(id = id.0, "interactive grab ended");
                            }
                            grab.ended = true;
                        }
                    }
                    InteractiveOp::Cancel => {
                        if let Some(grab) = self.interactive.as_mut().filter(|grab| grab.id == id) {
                            grab.cancelled = true;
                            grab.ended = true;
                        }
                    }
                    InteractiveOp::Abandon => {
                        if self.interactive.is_some_and(|grab| grab.id == id) {
                            logging::debug!(id = id.0, "interactive grab abandoned");
                            self.interactive = None;
                            self.drag = None;
                        }
                    }
                }
            }
            SurfaceEvent::LayerBinding { handle, explicit } => {
                let changed = if explicit {
                    self.layer_explicit.insert(handle)
                } else {
                    self.layer_explicit.remove(&handle)
                };
                if changed {
                    self.touched();
                }
            }
        }
    }

    fn touched(&mut self) {
        self.content = self.content.wrapping_add(1);
    }

    fn end_panel_authority(&mut self, id: SurfaceId) {
        let focused = self.focused == Some(id);
        let sibling = panels::sibling_close_source(self, id);
        self.panels
            .sibling_grants
            .retain(|opened, source| *opened != id && *source != id);
        let saved = self.panels.keyboard_returns.remove(&id).or_else(|| {
            if focused {
                self.panels.queued_panel_return(id)
            } else {
                None
            }
        });
        self.panels.revoke_corner_focus(id);
        self.panels.forget_focus_endpoint(id);
        self.panels.keyboard_openings.remove(&id);
        self.panels.button_presses.remove(&id);
        self.panels.released_returns.remove(&id);
        let protected = self.panels.protected_returns.remove(&id);
        self.panels.input_authority.remove(&id);
        if let Some(source) = sibling {
            // The press reached the opener just before the opened layer
            // unmapped. The focus queue may still hold its return on `id`.
            let saved = self.panels.keyboard_returns.remove(&source).or(saved);
            panels::consume_input(self, source);
            if let Some((_, prior)) = saved {
                self.panels.ended_return = Some((source, prior));
            }
        } else if (focused || (protected && self.panels.ended_return.is_none()))
            && let Some((_, prior)) = saved
        {
            self.panels.ended_return = Some((id, prior));
        }
    }

    fn forget(&mut self, id: SurfaceId) {
        // Teardown can erase the focused menu before a leave is queued.
        if self.focused == Some(id)
            && let Some(menu) = self.panels.popup_restores.get_mut(&id.0)
        {
            menu.fallback = Some(None);
        }
        self.end_panel_authority(id);
        self.losing_window(id);
        placement_menu::dismiss_target(self, id);
        self.expected_workspaces.remove(&id);
        self.visuals.remove(&id);
        self.placed.remove(&id);
        self.fullscreen.forget(id);
        self.presentation.forget(id);
        if self.interactive.is_some_and(|grab| grab.id == id) {
            self.interactive = None;
            self.drag = None;
        }
        self.minimize_lifo.retain(|entry| *entry != id);
        self.clear_placement(id);
        self.float_geometries.remove(&id);
        if self.focused == Some(id) {
            self.focused = None;
        }
    }

    /// The window `id` belongs to (its root, walked up; a managed toplevel),
    /// as `{id, generation}`: what presentation stats are kept for.
    fn window_of(&self, mut id: SurfaceId) -> Option<(u64, u64)> {
        for _ in 0..64 {
            match self.registry.get(id).and_then(|record| record.parent()) {
                Some(parent) => id = parent,
                None => break,
            }
        }
        let record = self.registry.get(id)?;
        record
            .role()
            .managed_toplevel()
            .then(|| (record.id().0, record.generation()))
    }

    /// The mapped flag, stamping the workspace on the false→true edge.
    /// Returns whether it changed.
    fn set_mapped(&mut self, id: SurfaceId, mapped: bool) -> bool {
        let was_mapped = self.registry.get(id).is_some_and(|record| record.mapped());
        if !mapped {
            // A hidden layer can commit its new configure before attaching
            // the first buffer of the pin. Only buffer loss ends its mapping.
            if was_mapped {
                self.end_panel_authority(id);
                self.losing_window(id);
            }
            placement_menu::dismiss_target(self, id);
        }
        let changed = self.registry.set_mapped(id, mapped).unwrap_or(false);
        if changed {
            logging::debug!(id = id.0, mapped, "window mapping changed");
        }
        if mapped && !was_mapped {
            self.presentation.mapped(id);
        }
        let current = self.current_workspace();
        let current = if mapped && !was_mapped {
            self.expected_workspaces.remove(&id).unwrap_or(current)
        } else {
            current
        };
        policy::workspaces::stamp_workspace_at_map(&mut self.registry, id, was_mapped, current);
        changed
    }

    /// Bind the window's uuid (and the client's pid) to the window's record
    /// (`initialize_surface_data`). A changed uuid mints a new generation
    /// inside the registry.
    pub fn bind_uuid(&mut self, handle: &SurfaceHandle, uuid: uuid::Uuid, pid: Option<u32>) {
        self.revision = self.revision.wrapping_add(1);
        self.touched();
        let Some(id) = self.registry.id_for_handle(handle) else {
            warn!("comp registry: uuid {uuid} for a surface with no role");
            return;
        };
        if let Err(error) = self.registry.bind_uuid(id, uuid) {
            warn!("comp registry: uuid {uuid} refused for {id:?}: {error:?}");
        }
        let _ = self.registry.set_pid(id, pid.map(u64::from));
    }

    /// A withdrawn X11 window maps again under the uuid it left with: a new
    /// role take (the generation bumps on every role take), the same
    /// uuid, mapped at once (readmit puts it straight back in the Space).
    pub fn readmit(
        &mut self,
        handle: SurfaceHandle,
        override_redirect: bool,
        uuid: uuid::Uuid,
        pid: Option<u32>,
    ) {
        self.apply(SurfaceEvent::RoleTaken {
            handle: handle.clone(),
            role: SurfaceRole::X11 { override_redirect },
            parent: None,
        });
        self.bind_uuid(&handle, uuid, pid);
        self.apply(SurfaceEvent::Placed(handle));
    }

    /// The record a `wl_surface` belongs to (an Xwayland-backed one resolves to
    /// its X window's record).
    pub fn id_for_surface(&self, surface: &WlSurface) -> Option<SurfaceId> {
        self.registry
            .id_for_handle(&SurfaceHandle::resolve(surface))
    }

    /// Moves whenever the registry may have changed.
    pub fn revision(&self) -> u64 {
        self.revision.wrapping_add(self.corners.changes())
    }

    /// Moves only when registry content (or the corner configuration)
    /// changed (`viud.truth`'s revision).
    pub fn content_revision(&self) -> u64 {
        self.content.wrapping_add(self.corners.changes())
    }

    /// The record holding the primary seat's keyboard focus, as the focus
    /// events left it.
    pub fn focused(&self) -> Option<SurfaceId> {
        self.focused
    }

    /// The default output's current workspace.
    pub fn current_workspace(&self) -> u32 {
        self.workspaces.current(self.default_output.as_ref())
    }

    /// Generation-checked visual attributes, including collapsed-group visibility.
    pub fn visual(&self, id: SurfaceId) -> comp_model::request::VisualAttributes {
        self.visuals
            .get(&id)
            .filter(|(generation, _)| {
                self.registry
                    .get(id)
                    .is_some_and(|r| r.generation() == *generation)
            })
            .map(|(_, v)| *v)
            .unwrap_or_default()
    }

    /// Whether the visual layer permits this window to be shown. Shared by
    /// pane-scale retention and reveal wakeups; policy hiding is separate.
    pub fn visually_visible(&self, id: SurfaceId) -> bool {
        self.visual(id).visible
    }

    /// Workspace-bearing records hidden by visuals, minimisation or workspace.
    pub fn hidden_id(&self, id: SurfaceId) -> bool {
        let current = self.current_workspace();
        self.registry.get(id).is_some_and(|record| {
            record.role().carries_workspace()
                && (!self.visually_visible(id)
                    || record.minimized()
                    || !policy::workspaces::on_workspace(&self.registry, record, current))
        })
    }

    /// [`Self::hidden_id`] by handle; a surface with no record is not hidden.
    pub fn hidden(&self, handle: &SurfaceHandle) -> bool {
        self.registry
            .id_for_handle(handle)
            .is_some_and(|id| self.hidden_id(id))
    }

    /// Commits with a buffer this record has made.
    pub fn commits(&self, id: SurfaceId) -> u64 {
        self.commits.get(&id).copied().unwrap_or(0)
    }

    /// A workspace change (switch, move, count) moved what is shown: both the
    /// edge pass (activity) and the truth revision (content) must see it.
    pub fn workspaces_changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.touched();
        self.causes.note("", "workspace.switch");
    }

    /// A non-volatile `input.*` leaf changed (the host passthrough): the edge
    /// pass and the truth revision must see it.
    pub fn input_changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.touched();
        self.causes.note("input", "props.set");
    }

    /// A configuration leaf outside `input.*` changed under `prefix` (the
    /// xwayland switch, a band, the lock phase, the binding toggle): the edge
    /// pass and the truth revision must see it, with `cause`.
    pub fn settings_changed(&mut self, prefix: &str, cause: &'static str) {
        self.revision = self.revision.wrapping_add(1);
        self.touched();
        self.causes.note(prefix, cause);
    }

    /// The renderer's occlusion decision changed for windows `ids`: the
    /// edge pass must diff their rows, with the `wayland.occlusion` cause.
    /// Not content (`viud.truth` carries no occlusion).
    pub fn occlusion_changed(&mut self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        for id in ids {
            self.causes.note_window(*id, "wayland.occlusion");
        }
    }

    pub fn layer_visibility_changed(&mut self, id: SurfaceId) {
        self.revision = self.revision.wrapping_add(1);
        self.causes.note(
            format!("surfaces.s{}.layer.visibility", id.0),
            "wayland.visibility",
        );
    }

    /// The `_NET_CURRENT_DESKTOP` requests queued since the last call.
    pub fn take_desktop_requests(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.desktop_requests)
    }

    /// The client window-state requests queued since the last call.
    pub fn take_requests(&mut self) -> Vec<(SurfaceId, WindowRequest)> {
        std::mem::take(&mut self.requests)
    }

    /// Keep the minimise LIFO in step with a minimised flag the policy just
    /// changed (the registry already holds the new value).
    pub fn note_minimized(&mut self, id: SurfaceId, minimized: bool) {
        self.minimize_lifo.retain(|entry| *entry != id);
        if minimized {
            self.minimize_lifo.push(id);
        }
        self.revision = self.revision.wrapping_add(1);
        self.touched();
        self.causes.note_window(id.0, "comp.window");
    }

    /// Rule 8: the current workspace's most recently minimised window,
    /// else the most recent anywhere.
    pub fn lifo_restore_candidate(&self) -> Option<SurfaceId> {
        let current = self.current_workspace();
        let live = |id: &&SurfaceId| {
            self.registry.get(**id).is_some_and(|record| {
                record.mapped() && record.minimized() && record.role().managed_toplevel()
            })
        };
        self.minimize_lifo
            .iter()
            .rev()
            .filter(live)
            .find(|id| {
                self.registry
                    .get(**id)
                    .is_some_and(|record| record.workspace() == Some(current))
            })
            .or_else(|| self.minimize_lifo.iter().rev().find(live))
            .copied()
    }

    /// Initial placement completed for the current role. Unlike `mapped`, this
    /// remains true across a null-buffer unmap until the role is retired.
    /// `SurfaceEvent::Placed` sets this for every initial geometry path (camera,
    /// parent, carried, X11), and readmit sets it too. It is independent of the
    /// usable-area-following `placements` map exposed by `placed_ids`.
    pub fn initially_placed(&self, id: SurfaceId) -> bool {
        self.placed.contains(&id)
    }

    /// Windows whose placement follows an output's usable area.
    pub fn placed_ids(&self) -> Vec<SurfaceId> {
        let mut ids: Vec<SurfaceId> = self.placements.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        ids
    }

    /// An output's usable area moved: the edge pass (`outputs.*.usable`) and
    /// the truth revision must see it.
    /// This pass's scene surfaces and the scene holding the keyboard (its
    /// host key), from the scene host's owner. Each scene keeps one reserved
    /// id; a scene that was not mapped last pass takes a fresh generation. A
    /// change moves the revision, so the edge pass diffs it.
    pub fn set_scene_surfaces(&mut self, inputs: Vec<scenes::SceneInput>, focus: Option<&str>) {
        let mut rows = Vec::with_capacity(inputs.len());
        for input in inputs {
            let id = match self.scenes.ids.get(&input.key) {
                Some(id) => *id,
                None => {
                    let id = self.registry.reserve_id();
                    self.scenes.ids.insert(input.key.clone(), id);
                    id
                }
            };
            let generation = match self.scenes.rows.iter().find(|row| row.id == id) {
                Some(row) => row.generation,
                None => self.registry.reserve_generation(),
            };
            rows.push(scenes::SceneRow {
                id,
                generation,
                input,
            });
        }
        // Only a mapped scene can hold the keyboard.
        let focus = focus
            .and_then(|key| self.scenes.id_of(key))
            .filter(|id| rows.iter().any(|row| row.id == *id));
        if rows != self.scenes.rows || focus != self.scenes.focus {
            self.scenes.rows = rows;
            self.scenes.focus = focus;
            self.revision = self.revision.wrapping_add(1);
            self.touched();
            // The same change as Quoin mapping a layer surface.
            self.causes.note("surfaces", "wayland.map");
        }
    }

    pub fn outputs_changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.touched();
        self.causes.note("outputs", "layer.arrange");
    }

    /// An output's current generation (0: never seen).
    pub fn output_generation(&self, name: &str) -> u64 {
        self.output_generations
            .get(name)
            .map_or(0, |entry| entry.generation)
    }

    /// Fold the outputs present now into the generations: a new or changed
    /// output, or one back after removal, moves to its next generation; a
    /// gone one keeps its number for its return. Returns whether anything
    /// moved (the truth revision then moves too).
    pub fn observe_outputs(&mut self, present: &BTreeMap<String, OutputSignature>) -> bool {
        let mut changed = false;
        for (name, entry) in &mut self.output_generations {
            if entry.signature.is_some() && !present.contains_key(name) {
                entry.signature = None;
                changed = true;
            }
        }
        for (name, signature) in present {
            let entry = self.output_generations.entry(name.clone()).or_default();
            if entry.signature != Some(*signature) {
                entry.generation = entry.generation.saturating_add(1);
                entry.signature = Some(*signature);
                changed = true;
            }
        }
        if changed {
            self.touched();
            self.causes.note("outputs", "output.geometry");
        }
        changed
    }

    /// The default output's usable area, when known.
    pub fn default_usable(&self) -> Option<Rectangle<i32, Logical>> {
        let name = &self.default_output.as_ref()?.name;
        self.usable.get(name).copied()
    }

    pub fn placement(&self, id: SurfaceId) -> Placement {
        self.placements
            .get(&id)
            .map(|(placement, _)| placement.clone())
            .unwrap_or_default()
    }

    fn clear_placement(&mut self, id: SurfaceId) {
        if let Some((_, window)) = self.placements.remove(&id) {
            decor::window::set_constrained(&window, false);
            protocols::window::shell::set_tiled(&window, false);
        }
    }

    pub fn set_placement(
        &mut self,
        id: SurfaceId,
        window: &smithay::desktop::Window,
        placement: Placement,
    ) {
        decor::window::set_constrained(window, placement.constrained());
        protocols::window::shell::set_tiled(window, matches!(placement, Placement::Tiled { .. }));
        if self.placement(id) != placement {
            let output = placement
                .output()
                .map(str::to_owned)
                .or_else(|| self.float_geometry(id).map(|saved| saved.output))
                .or_else(|| self.placement(id).output().map(str::to_owned));
            if let Some(record) = self.registry.get(id) {
                self.placement_events.borrow_mut().push(
                    comp_model::observation::ObservationRecord::PlacementChanged {
                        id: id.0,
                        generation: record.generation(),
                        placement: placement.name(),
                        output: output.map(|name| comp_model::snapshot::output_key(&name)),
                        event_seq: 0,
                    },
                );
            }
            logging::debug!(id = id.0, from = ?self.placement(id), to = ?placement, "window placement changed");
            if placement == Placement::Floating {
                self.placements.remove(&id);
            } else {
                self.placements.insert(id, (placement, window.clone()));
            }
            self.revision = self.revision.wrapping_add(1);
            self.touched();
            self.causes.note_window(id.0, "comp.window");
        }
    }

    pub fn float_geometry(&self, id: SurfaceId) -> Option<FloatGeometry> {
        self.float_geometries.get(&id).cloned()
    }

    pub fn take_placement_events(&self) -> Vec<comp_model::observation::ObservationRecord> {
        std::mem::take(&mut *self.placement_events.borrow_mut())
    }

    pub fn queue_placement_menu(&self, payload: serde_json::Value) {
        self.placement_events.borrow_mut().push(
            comp_model::observation::ObservationRecord::PlacementRequested {
                payload,
                event_seq: 0,
            },
        );
    }

    pub fn queue_decorations_changed(
        &self,
        id: SurfaceId,
        generation: u64,
        title_bar: &'static str,
        by: &'static str,
    ) {
        self.placement_events.borrow_mut().push(
            comp_model::observation::ObservationRecord::DecorationsChanged {
                id: id.0,
                generation,
                title_bar,
                by,
                event_seq: 0,
            },
        );
    }

    pub fn float_snapshot(
        &self,
        id: SurfaceId,
    ) -> Option<comp_model::snapshot::FloatGeometrySnapshot> {
        self.float_geometry(id)
            .map(|saved| comp_model::snapshot::FloatGeometrySnapshot {
                x: saved.location.x,
                y: saved.location.y,
                w: saved.size.w,
                h: saved.size.h,
                output: comp_model::snapshot::output_key(&saved.output),
            })
    }

    /// Only a transition out of Floating may replace the saved geometry.
    pub fn save_float_geometry(&mut self, id: SurfaceId, geometry: FloatGeometry) {
        if self.placement(id) == Placement::Floating {
            self.float_geometries.insert(id, geometry);
        }
    }

    pub fn tile_spec(&self, output: &str, workspace: u32) -> comp_model::tiling::SplitSpec {
        self.tile_specs
            .get(&(output.to_owned(), workspace))
            .copied()
            .unwrap_or_default()
    }

    pub fn saved_tile_splits(&self) -> serde_json::Value {
        let specs = self
            .tile_specs
            .iter()
            .filter(|((_, workspace), _)| *workspace <= self.workspaces.count);
        // Keep the live layout first if new splits push the saved set over
        // the cap. The other rows may belong to displays still to be seen.
        let splits: Vec<_> = specs
            .clone()
            .filter(|((output, _), _)| self.usable.contains_key(output))
            .chain(specs.filter(|((output, _), _)| !self.usable.contains_key(output)))
            .take(MAX_SAVED_TILE_SPLITS)
            .map(|((output, workspace), spec)| {
                serde_json::json!({"output": output, "workspace": workspace, "spec": spec.body()})
            })
            .collect();
        serde_json::Value::Array(splits)
    }

    pub fn restore_tile_splits(&mut self, splits: &serde_json::Value) {
        self.tile_client_revision = None;
        // Outputs may be mapped in stages or absent for a whole session.
        // A work-area refresh only retires a split on known removal.
        for row in splits
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_SAVED_TILE_SPLITS)
        {
            let Some(output) = row["output"].as_str().filter(|name| {
                name.len() <= 256 && !name.trim().is_empty() && !name.chars().any(char::is_control)
            }) else {
                continue;
            };
            let Some(workspace) = row["workspace"]
                .as_u64()
                .filter(|index| (1..=u64::from(self.workspaces.count)).contains(index))
            else {
                continue;
            };
            if let Some(spec) = comp_model::tiling::SplitSpec::parse(&row["spec"]) {
                self.tile_specs
                    .entry((output.into(), workspace as u32))
                    .or_insert(spec);
            }
        }
    }

    pub fn has_tile_layout(&self) -> bool {
        !self.tile_views.is_empty()
            || self
                .placements
                .values()
                .any(|(placement, _)| matches!(placement, Placement::Tiled { .. }))
    }

    /// Diff the final tile view at publication time, keeping the last view
    /// through an accepted session lock.
    pub fn observe_tiles(
        &mut self,
        space: &smithay::desktop::Space<smithay::desktop::Window>,
        locked: bool,
    ) -> Vec<comp_model::observation::ObservationRecord> {
        tile_layout::observe(self, space, locked)
    }

    /// The inner gap between tiles, in logical pixels.
    pub fn tile_gap(&self) -> i32 {
        i32::try_from(self.tile_gap).unwrap_or(i32::MAX)
    }

    /// Follow `window.gaps`, whether it changed. A change takes effect on the
    /// next usable-area refresh, which re-places every tiled window; the
    /// caller runs one at once.
    pub fn set_tile_gap(&mut self, gap: u32) -> bool {
        let changed = std::mem::replace(&mut self.tile_gap, gap) != gap;
        if changed {
            tile_layout::reset_fit_budgets(self);
        }
        changed
    }

    /// Whether a layer surface named its output.
    pub fn layer_explicit(&self, handle: &SurfaceHandle) -> bool {
        self.layer_explicit.contains(handle)
    }
}

#[cfg(test)]
mod panel_return_tests {
    use super::*;

    #[test]
    fn hidden_layer_configure_preserves_corner_click_until_unmap() {
        let mut comp = CompState::default();
        let (id, _) = comp
            .registry
            .take_role(SurfaceHandle::X11(1), SurfaceRole::Layer, None)
            .unwrap();
        let key = ("example".to_owned(), "bottom".to_owned());
        let seat = surfaces::SeatKind::Human;
        let corner_key = (key.0.clone(), key.1.clone(), seat);
        comp.panels.corner_focus.insert(
            corner_key.clone(),
            panels::CornerFocusClick {
                reporter_connection: None,
                serial: smithay::utils::Serial::from(1),
                reporter: "shell".into(),
                generation: None,
                surface: "viu-panel-bottom".into(),
                owner: None,
                layer: Some((id, comp.registry.get(id).unwrap().generation())),
                claimed: true,
            },
        );
        comp.panels
            .focus_owed
            .insert(key.clone(), ("shell".into(), None, seat));
        assert!(!comp.set_mapped(id, false));
        assert!(comp.panels.corner_focus.contains_key(&corner_key));
        assert!(comp.panels.focus_owed.contains_key(&key));
        assert!(comp.set_mapped(id, true));
        assert!(comp.set_mapped(id, false));
        assert!(!comp.panels.corner_focus.contains_key(&corner_key));
        assert!(!comp.panels.focus_owed.contains_key(&key));
    }

    /// Two mapped toplevels and a move of the first, as the dispatcher
    /// reports one: the tiling drag and the grab both live.
    fn moving_window() -> (CompState, SurfaceId) {
        let mut comp = CompState::default();
        let (id, _) = comp
            .registry
            .take_role(SurfaceHandle::X11(1), SurfaceRole::Toplevel, None)
            .unwrap();
        let (other, _) = comp
            .registry
            .take_role(SurfaceHandle::X11(2), SurfaceRole::Toplevel, None)
            .unwrap();
        assert!(comp.set_mapped(id, true));
        assert!(comp.set_mapped(other, true));
        comp.apply(SurfaceEvent::Interactive {
            handle: SurfaceHandle::X11(1),
            op: InteractiveOp::Begin {
                edges: 0,
                pointer: (0.0, 0.0).into(),
                source: InteractiveSource::Client,
            },
        });
        assert!(comp.interactive.is_some_and(|grab| grab.id == id));
        assert!(comp.drag.is_some());
        (comp, id)
    }

    fn op(comp: &mut CompState, window: u32, op: InteractiveOp) {
        comp.apply(SurfaceEvent::Interactive {
            handle: SurfaceHandle::X11(window),
            op,
        });
    }

    #[test]
    fn an_unmap_leaves_a_clients_own_move_alone() {
        let (mut comp, id) = moving_window();
        // The client null-attaches mid-move and maps again: its move goes on.
        assert!(comp.set_mapped(id, false));
        assert!(comp.interactive.is_some_and(|grab| grab.id == id));
        assert!(comp.drag.is_some());
        assert!(comp.set_mapped(id, true));
        op(&mut comp, 1, InteractiveOp::Update { dx: 5.0, dy: 3.0 });
        let grab = comp.interactive.unwrap();
        assert_eq!(grab.delta, (5.0, 3.0));
        assert!(grab.updated);
        op(&mut comp, 1, InteractiveOp::End);
        assert!(comp.interactive.unwrap().ended);
        assert!(comp.drag.is_some());
    }

    #[test]
    fn an_abandoned_shortcut_drag_is_gone_and_what_follows_finds_nothing() {
        let (mut comp, id) = moving_window();
        // Another window's Abandon is not this drag's.
        op(&mut comp, 2, InteractiveOp::Abandon);
        assert!(comp.interactive.is_some_and(|grab| grab.id == id));
        assert!(comp.drag.is_some());
        // The unmap, then what ending the dispatcher grab queues.
        assert!(comp.set_mapped(id, false));
        op(&mut comp, 1, InteractiveOp::End);
        op(&mut comp, 1, InteractiveOp::Abandon);
        assert_eq!(comp.interactive, None);
        assert!(comp.drag.is_none());
        for late in [
            InteractiveOp::Update { dx: 5.0, dy: 3.0 },
            InteractiveOp::End,
            InteractiveOp::Cancel,
        ] {
            op(&mut comp, 1, late);
            assert_eq!(comp.interactive, None, "after {late:?}");
            assert!(comp.drag.is_none(), "after {late:?}");
        }
    }

    #[test]
    fn a_remapped_or_recreated_layer_inherits_no_deferred_release() {
        let handle = SurfaceHandle::X11(1);
        for end in [
            SurfaceEvent::Buffer {
                handle: handle.clone(),
                attached: false,
            },
            SurfaceEvent::Dormant(handle.clone()),
            SurfaceEvent::Destroyed(handle.clone()),
        ] {
            let mut comp = CompState::default();
            let (id, generation) = comp
                .registry
                .take_role(handle.clone(), SurfaceRole::Layer, None)
                .unwrap();
            assert!(comp.set_mapped(id, true));
            comp.panels.keyboard_returns.insert(id, (generation, None));
            comp.panels.defer_release(id);
            comp.apply(end);
            assert!(comp.panels.keyboard_returns.is_empty());
            assert!(comp.panels.released_returns.is_empty());
            assert!(comp.panels.keyboard_openings.is_empty());
            comp.apply(SurfaceEvent::RoleTaken {
                handle: handle.clone(),
                role: SurfaceRole::Layer,
                parent: None,
            });
            let next = comp.registry.id_for_handle(&handle).unwrap();
            assert!(comp.set_mapped(next, true));
            assert!(!comp.panels.released_returns.contains_key(&next));
        }
    }

    #[test]
    fn role_end_discards_queued_focus_before_recreation() {
        let mut comp = CompState::default();
        let (w, p) = (SurfaceId(1), SurfaceId(2));
        comp.panels
            .focus_changes
            .push((Some(p.0), Some(w.0), false));
        comp.panels.last_focus_change = Some((Some(p.0), Some(w.0)));
        comp.end_panel_authority(p);
        assert!(
            comp.panels.focus_changes == vec![(None, Some(w.0), false)],
            "ended incarnation retained queued focus"
        );
        assert_eq!(comp.panels.last_focus_change, Some((None, Some(w.0))));
        assert!(comp.panels.keyboard_returns.is_empty());
    }

    #[test]
    fn ended_target_keeps_the_survivors_departure_in_order() {
        let mut comp = CompState::default();
        let (a, b, w) = (SurfaceId(1), SurfaceId(2), SurfaceId(3));
        comp.focused = Some(b);
        comp.panels.keyboard_returns.insert(a, (1, Some(w)));
        comp.panels.protected_returns.insert(a);
        comp.panels.focus_changes = vec![(Some(b.0), Some(a.0), false), (Some(9), Some(8), true)];
        comp.end_panel_authority(b);
        assert_eq!(
            comp.panels.focus_changes,
            vec![(None, Some(a.0), false), (Some(9), Some(8), true)],
            "teardown lost survivor departure"
        );
        for (_, from, guarded) in std::mem::take(&mut comp.panels.focus_changes) {
            comp.panels.note_departure(from, guarded);
        }
        assert_eq!(comp.panels.ended_return, Some((b, Some(w))));
        assert!(
            !comp.panels.keyboard_returns.contains_key(&a),
            "survivor kept stale return"
        );
        assert!(!comp.panels.protected_returns.contains(&a));
    }

    #[test]
    fn ended_source_keeps_the_survivors_enter_in_order() {
        let mut comp = CompState::default();
        let (a, b) = (SurfaceId(1), SurfaceId(2));
        comp.panels.focus_changes = vec![(Some(9), Some(8), true), (Some(a.0), Some(b.0), false)];
        comp.panels.last_focus_change = Some((Some(a.0), Some(b.0)));
        comp.end_panel_authority(b);
        assert_eq!(
            comp.panels.focus_changes,
            vec![(Some(9), Some(8), true), (Some(a.0), None, false)],
            "teardown lost survivor enter"
        );
        assert_eq!(comp.panels.last_focus_change, Some((Some(a.0), None)));
    }

    #[test]
    fn click_from_ended_panel_to_survivor_in_one_flush_uses_fallback() {
        let mut comp = CompState::default();
        let (a, b, window) = (SurfaceId(1), SurfaceId(2), SurfaceId(3));
        comp.focused = Some(a);
        comp.panels.keyboard_returns.insert(b, (1, Some(window)));
        comp.panels
            .focus_changes
            .push((Some(a.0), Some(b.0), false));
        // B ends before arbitration consumes the click observation. Its saved
        // window is discarded: the surviving enter has no prior to chain.
        comp.end_panel_authority(b);
        assert_eq!(comp.panels.ended_return, None);
        assert!(!comp.panels.keyboard_returns.contains_key(&b));
        assert_eq!(comp.panels.focus_changes, vec![(Some(a.0), None, false)]);
    }

    #[test]
    fn interrupted_end_keeps_a_return_without_overriding_the_focused_end() {
        let mut comp = CompState::default();
        let a = SurfaceId(1);
        let b = SurfaceId(2);
        comp.focused = Some(b);
        comp.panels
            .keyboard_returns
            .insert(a, (1, Some(SurfaceId(101))));
        comp.panels
            .keyboard_returns
            .insert(b, (1, Some(SurfaceId(102))));
        comp.panels.protected_returns.insert(a);
        comp.end_panel_authority(a);
        assert_eq!(comp.panels.ended_return, Some((a, Some(SurfaceId(101)))));
        comp.end_panel_authority(b);
        assert_eq!(comp.panels.ended_return, Some((b, Some(SurfaceId(102)))));
        assert!(comp.panels.protected_returns.is_empty());
    }

    #[test]
    fn concurrent_panel_ends_keep_only_the_focused_displaced_window() {
        let mut comp = CompState::default();
        let (a, b, first, second) = (SurfaceId(1), SurfaceId(2), SurfaceId(101), SurfaceId(102));
        comp.focused = Some(a);
        comp.panels.keyboard_returns.insert(a, (1, Some(first)));
        comp.panels.keyboard_returns.insert(b, (2, Some(second)));
        comp.end_panel_authority(a);
        comp.end_panel_authority(b);
        assert_eq!(
            comp.panels.ended_return,
            Some((a, Some(first))),
            "unfocused teardown replaced displaced window"
        );
        assert!(comp.panels.keyboard_returns.is_empty());
    }
}
