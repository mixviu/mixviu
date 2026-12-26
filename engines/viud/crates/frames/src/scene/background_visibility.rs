// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Geometry comes from the actual render plan. The loop folds output and lock
//! state independently of presentation, including when no frame can run.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use comp_model::snapshot::{LayerVisibility, LayerVisibilityReason as Reason};
use dispatcher::frame::SceneDispatch;
use dispatcher::wire::{background_visibility as wire, trait_::surface_event::SurfaceHandle};
use scenegraph::{
    node::{CoverageOwner, Plan},
    scene::element::SceneElement,
};
use smithay::backend::renderer::element::{Element, Id};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::backend::renderer::{ImportAll, ImportDma, ImportMem, Renderer, Texture};
use smithay::desktop::{Space, Window, layer_map_for_output};
use smithay::output::Output;
use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};
use smithay::utils::{IsAlive, Physical, Rectangle, Scale, Size};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::{ExclusiveZone, Layer, LayerSurfaceCachedState};
use world::camera::transform::translate::slot;
use world::comp::{CompState, fullscreen, geometry, placement::Placement};
use world::state::{Loop, StatusSession};
use world::window::interface::record::window::LoopWindow;

type Rect = Rectangle<i32, Physical>;

#[derive(Default)]
struct Coverage {
    revision: u64,
    covered: HashSet<WlSurface>,
    // Windows whose own elements filled the zone-0 area on their last draw.
    own_cover: HashSet<Window>,
    deferred: bool,
}

#[derive(Default)]
struct Backgrounds {
    by_output: HashMap<Output, Coverage>,
    output_off: HashSet<Output>,
    next_off: HashSet<Output>,
    previous: HashSet<WlSurface>,
    sampled: bool,
    stamp: Option<(u64, bool, bool, bool, bool)>,
}

thread_local! {
    static BACKGROUNDS: RefCell<Backgrounds> = RefCell::new(Backgrounds::default());
}

/// Native may retain an advertised output after its scanout pipe goes away.
pub fn native_outputs_off(outputs: impl Iterator<Item = Output>) {
    BACKGROUNDS.with_borrow_mut(|state| {
        state.next_off.extend(outputs);
        if state.output_off != state.next_off {
            std::mem::swap(&mut state.output_off, &mut state.next_off);
            state.stamp = None;
        }
        state.next_off.clear();
    });
}

// Match the damage tracker. Window elements already carry their zoom and crop.
// The later preferred-scale event only requests future client buffers.
fn output_geometry(output: &Output, size: Size<i32, Physical>) -> (Rect, Scale<f64>) {
    let bounds = Rectangle::from_size(output.current_transform().invert().transform_size(size));
    (
        bounds,
        Scale::from(output.current_scale().fractional_scale()),
    )
}

pub(super) fn pending_revision(lp: &Loop) -> Option<u64> {
    let output = lp.inner.current_output();
    let revision = lp
        .state
        .redraw
        .coverage_revision_for(&world::state::output_key(output));
    (!matches!(lp.inner.status_session, StatusSession::Paused)
        && BACKGROUNDS.with_borrow(|state| {
            state
                .by_output
                .get(output)
                .is_none_or(|entry| entry.revision != revision)
        }))
    .then_some(revision)
}

pub(super) fn sample<R>(
    lp: &Loop,
    renderer: &mut R,
    size: Size<i32, Physical>,
    plan: Plan<R>,
    revision: u64,
) -> (Vec<SceneElement<R>>, Vec<dispatcher::frame::ElementMeta>)
where
    R: Renderer + ImportAll + ImportDma + ImportMem + SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    lp.state.redraw.trace_coverage_sample();
    let output = lp.inner.current_output();
    let (bounds, scale) = output_geometry(output, size);
    let comp = &lp.inner.comp;
    let space = &lp.inner.space_state().state;
    BACKGROUNDS.with_borrow_mut(|state| {
        let entry = state.by_output.entry(output.clone()).or_default();
        let mut opaque = HashMap::<Window, Vec<Rect>>::new();
        let mut seen = HashSet::new();
        let mut culled = Vec::new();
        let mut covered = HashSet::new();
        let result = plan.lower_observing_coverage(
            renderer,
            Some(&mut |owner, elements| match owner {
                CoverageOwner::Window(window) => {
                    let eligible = window.alive() && cover_window(comp, space, &window, output);
                    let rects = opaque.entry(window).or_default();
                    if eligible {
                        rects.extend(opaque_pixels(elements, scale, bounds));
                    }
                }
                CoverageOwner::CulledWindow(window, reach) => {
                    seen.insert(window.clone());
                    if window.alive()
                        && entry.own_cover.contains(&window)
                        && cover_window(comp, space, &window, output)
                    {
                        culled.push((window, reach));
                    }
                }
                CoverageOwner::Background(surface) => {
                    let Some(area) = background_area(output, &surface, bounds, scale, elements)
                    else {
                        return;
                    };
                    if opaque.values().any(|rects| fully_covered(area, rects))
                        || culled.iter().any(|(window, reach)| {
                            reach.contains_rect(area) && !opaque.contains_key(window)
                        })
                    {
                        covered.insert(surface);
                    }
                }
            }),
        );
        entry.own_cover.retain(|window| {
            window.alive() && seen.contains(window) && !opaque.contains_key(window)
        });
        if let Some(area) = zone_zero_area(output, bounds, scale) {
            entry.own_cover.extend(
                opaque
                    .into_iter()
                    .filter_map(|(window, rects)| fully_covered(area, &rects).then_some(window)),
            );
        }
        entry.revision = revision;
        // The same cover after unlock still needs to replace Locked.
        state.sampled |= std::mem::take(&mut entry.deferred) || entry.covered != covered;
        entry.covered = covered;
        result
    })
}

/// Inspect the kept answer after a render in the test harness.
#[doc(hidden)]
pub fn has_own_cover(output: &Output, window: &Window) -> bool {
    BACKGROUNDS.with_borrow(|state| {
        state
            .by_output
            .get(output)
            .is_some_and(|entry| entry.own_cover.contains(window))
    })
}

// A hidden cover window counts only on what its own pixels showed when it
// was last drawn here, whatever wallpapers were mapped then. Two cases lag:
// a window that arrived here hidden reads exposed until it is first drawn,
// and one that changed its own opacity while hidden reads covered until it
// is next drawn. In both, every wallpaper client on this output sees one
// edge of that window's occlusion, the bit its owner reads from frame
// callbacks. Only that owner or the user can set either case up, and
// neither reading hides a wallpaper the user can see. A window opaque over
// the zone-0 area but not over all its reach can read covered for a larger
// wallpaper while hidden. A floating window can still move these edges.
fn cover_window(comp: &CompState, space: &Space<Window>, window: &Window, output: &Output) -> bool {
    let Some(id) =
        SurfaceHandle::of_window(window).and_then(|handle| comp.registry.id_for_handle(&handle))
    else {
        return false;
    };
    if window.is_fullscreen() {
        return space.output_geometry(output).is_some_and(|area| {
            space.element_location(window) == Some(area.loc)
                && slot::expected_size(window) == Some(area.size)
                && fullscreen::output_in_space(space, window, comp.fullscreen.selected(id)).as_ref()
                    == Some(output)
        });
    }
    let Placement::Maximized { output: name } = comp.placement(id) else {
        return false;
    };
    space
        .outputs()
        .find(|candidate| candidate.name() == name && space.output_geometry(candidate).is_some())
        == Some(output)
        && geometry::placement_area(comp, space, id, window).is_some_and(|area| {
            space.element_location(window) == Some(area.loc)
                && slot::decided_size(window) == Some(area.size)
        })
}

fn opaque_pixels(
    elements: impl IntoIterator<Item = impl Element>,
    scale: Scale<f64>,
    bounds: Rect,
) -> Vec<Rect> {
    let mut opaque = Vec::new();
    for element in elements {
        if element.alpha() != 1.0 {
            continue;
        }
        let geometry = element.geometry(scale);
        opaque.extend(element.opaque_regions(scale).iter().filter_map(|region| {
            let mut region = *region;
            region.loc += geometry.loc;
            region.intersection(geometry)?.intersection(bounds)
        }));
    }
    opaque
}

fn zone_zero_area(output: &Output, bounds: Rect, scale: Scale<f64>) -> Option<Rect> {
    layer_map_for_output(output)
        .non_exclusive_zone()
        .to_physical_precise_round(scale)
        .intersection(bounds)
}

/// Accept a background only when its root matches the area it was configured
/// to fill and its surface tree stays inside that area.
fn background_area(
    output: &Output,
    surface: &WlSurface,
    bounds: Rect,
    scale: Scale<f64>,
    tree: &[impl Element],
) -> Option<Rect> {
    let id = Id::from_wayland_resource(surface);
    let root = tree.iter().find(|element| element.id() == &id)?;
    let layer = with_states(surface, |states| {
        *states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current()
    });
    if layer.layer != Layer::Background {
        return None;
    }
    // Backdrop uses zone 0. The map reserves panel edges before placing it.
    // A layer ignoring reservations uses the same logical output size as the
    // layer map. Convert to physical pixels and clip to the output bounds.
    let area = match layer.exclusive_zone {
        ExclusiveZone::Neutral => zone_zero_area(output, bounds, scale)?,
        ExclusiveZone::DontCare => Rectangle::from_size(output.logical_size()?)
            .to_physical_precise_round(scale)
            .intersection(bounds)?,
        ExclusiveZone::Exclusive(_) => bounds,
    };
    let root = root.geometry(scale).intersection(bounds)?;
    (root == area
        && tree
            .iter()
            .filter_map(|e| e.geometry(scale).intersection(bounds))
            .all(|rect| area.contains_rect(rect)))
    .then_some(area)
}

// Start from the full area for each eligible window. Its own content and
// chrome can fill it together, using the opaque regions from the render plan.
fn fully_covered(area: Rect, opaque: &[Rect]) -> bool {
    area.subtract_rects(opaque.iter().copied()).is_empty()
}

/// Called on normal compositor dispatch, before snapshot reads and after
/// controls. An unchanged scene and power/lock state costs only a stamp check.
pub fn service(lp: &mut Loop, parked: bool, dpms_off: bool) {
    let locked = world::comp::session_lock::active(lp);
    let blanked = lp.inner.comp.blank.blanked();
    let parked = parked || matches!(lp.inner.status_session, StatusSession::Paused);
    let revision = lp.state.redraw.coverage_revision();
    let stamp = (revision, locked, blanked, parked, dpms_off);
    BACKGROUNDS.with_borrow_mut(|state| {
        if state.stamp == Some(stamp) && !state.sampled {
            return;
        }
        state.stamp = Some(stamp);
        state.sampled = false;
        let space = &lp.inner.space_state().state;
        state
            .by_output
            .retain(|output, _| space.outputs().any(|current| current == output));
        let mut next = HashMap::new();
        for output in space.outputs() {
            let revision = lp
                .state
                .redraw
                .coverage_revision_for(&world::state::output_key(output));
            let off =
                dpms_off || output.current_mode().is_none() || state.output_off.contains(output);
            for layer in layer_map_for_output(output)
                .layers()
                .filter(|layer| layer.layer() == Layer::Background)
            {
                let surface = layer.wl_surface();
                let mapped = with_renderer_surface_state(surface, |state| state.buffer().is_some())
                    .unwrap_or(false);
                let entry = state.by_output.get_mut(output);
                let covered = entry.as_ref().is_some_and(|e| e.covered.contains(surface));
                let reason = output_reason(
                    locked,
                    blanked,
                    off,
                    parked,
                    mapped,
                    world::comp::panels::concealed(surface),
                    covered,
                );
                let reason = if let Some(entry) = entry {
                    let current = current_reason(reason, entry.revision, revision);
                    entry.deferred |= current.is_none();
                    current
                } else {
                    Some(reason)
                };
                next.entry(surface.clone())
                    .and_modify(|other| *other = merge(*other, reason))
                    .or_insert(reason);
            }
        }
        for old in state.previous.drain() {
            if old.is_alive() && !next.contains_key(&old) {
                publish(lp, &old, Reason::Unmapped);
            }
        }
        for (surface, reason) in next {
            // A deferred surface is still mapped. Preserve its previous edge.
            if let Some(reason) = reason {
                publish(lp, &surface, reason);
            }
            state.previous.insert(surface);
        }
    });
}

fn current_reason(reason: Reason, sampled: u64, revision: u64) -> Option<Reason> {
    (reason != Reason::Covered || sampled == revision).then_some(reason)
}

// Only a definite exposure can settle the result while another output waits.
fn merge(a: Option<Reason>, b: Option<Reason>) -> Option<Reason> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(Reason::Exposed), _) | (_, Some(Reason::Exposed)) => Some(Reason::Exposed),
        _ => None,
    }
}

fn output_reason(
    locked: bool,
    blanked: bool,
    off: bool,
    parked: bool,
    mapped: bool,
    concealed: bool,
    covered: bool,
) -> Reason {
    if locked {
        Reason::Locked
    } else if blanked {
        Reason::Blanked
    } else if off {
        Reason::OutputOff
    } else if parked {
        Reason::Parked
    } else if !mapped {
        Reason::Unmapped
    } else if concealed {
        Reason::Concealed
    } else if covered {
        Reason::Covered
    } else {
        Reason::Exposed
    }
}

fn publish(lp: &mut Loop, surface: &WlSurface, reason: Reason) {
    if wire::set(surface, LayerVisibility::new(reason))
        && let Some(id) = lp
            .inner
            .comp
            .registry
            .id_for_handle(&SurfaceHandle::wl(surface))
    {
        lp.inner.comp.layer_visibility_changed(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::renderer::element::{Id, Kind, solid::SolidColorRenderElement};
    use smithay::backend::renderer::gles::GlesRenderer;
    use smithay::backend::renderer::utils::CommitCounter;
    use smithay::output::{Mode, PhysicalProperties, Scale as OutputScale, Subpixel};
    use smithay::utils::Transform;
    use world::canvas::draw::element::Element as Canvas;
    use world::window::draw::element::{Element as Window, RawElement, Untransformed};

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn test_output(name: &str) -> Output {
        Output::new(
            name.into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "Example".into(),
                model: "Panel".into(),
                serial_number: String::new(),
            },
        )
    }

    #[test]
    fn duplicate_off_outputs_cannot_hide_an_output_returning() {
        let a = test_output("a");
        let b = test_output("b");
        native_outputs_off([a.clone(), b.clone()].into_iter());
        native_outputs_off([a.clone(), a].into_iter());
        BACKGROUNDS.with_borrow(|state| assert!(!state.output_off.contains(&b)));
    }

    #[test]
    fn silent_setup_on_b_does_not_extend_a_deferred_cover_on_a() {
        use protocols::redraw::schedule::{RedrawReason, Schedule};
        let mut s = Schedule::new();
        s.rendering("a");
        s.rendering("b");
        let old = s.coverage_revision_for("a");
        s.request_for(RedrawReason::Commit);
        assert_eq!(
            current_reason(Reason::Covered, old, s.coverage_revision_for("a")),
            None
        );
        s.rendering("a");
        let sampled = s.coverage_revision_for("a");
        s.rendering("b");
        s.request_pipe_silent("b", RedrawReason::Output);
        assert!(!s.needs("a"));
        assert!(s.needs("b"));
        assert_ne!(sampled, s.coverage_revision_for("b"));
        assert_eq!(
            current_reason(Reason::Covered, sampled, s.coverage_revision_for("a")),
            Some(Reason::Covered)
        );
    }

    fn geometry(transform: Transform, factor: f64, mode: (i32, i32)) -> (Rect, Scale<f64>) {
        let output = test_output("test");
        output.change_current_state(
            Some(Mode {
                size: mode.into(),
                refresh: 60000,
            }),
            Some(transform),
            Some(OutputScale::Fractional(factor)),
            None,
        );
        let (bounds, scale) = output_geometry(&output, mode.into());
        assert_eq!(bounds, rect(0, 0, 300, 150));
        assert_eq!(scale, Scale::from(factor));
        (bounds, scale)
    }

    #[test]
    fn rotated_window_coverage() {
        let (bounds, scale) = geometry(Transform::_90, 1.0, (150, 300));
        let visible = |offset| {
            let content = RawElement::<GlesRenderer>::SolidBox(SolidColorRenderElement::new(
                Id::new(),
                rect(0, 0, 200, 100),
                CommitCounter::default(),
                [0.0, 0.0, 0.0, 1.0],
                Kind::Unspecified,
            ));
            let window = Window::transformed(
                Untransformed::Plain(content),
                1.5,
                (offset, 0).into(),
                bounds,
            )
            .unwrap();
            let higher = [SceneElement::Canvas(Canvas::Window(window))];
            let opaque = opaque_pixels(&higher, scale, bounds);
            let covered = fully_covered(bounds, &opaque);
            LayerVisibility::new(output_reason(
                false, false, false, false, true, false, covered,
            ))
        };
        assert_eq!(visible(0), LayerVisibility::new(Reason::Covered));
        assert_eq!(visible(-1), LayerVisibility::new(Reason::Exposed));
    }

    #[test]
    fn fractional_texture_coverage() {
        use smithay::backend::renderer::element::texture::TextureRenderElement;

        #[derive(Debug)]
        struct TestTexture;
        impl Texture for TestTexture {
            fn width(&self) -> u32 {
                200
            }
            fn height(&self) -> u32 {
                100
            }
            fn format(&self) -> Option<smithay::backend::allocator::Fourcc> {
                None
            }
        }

        let (bounds, scale) = geometry(Transform::Normal, 1.5, (300, 150));
        let covered = |x: f64, scale| {
            let texture = TextureRenderElement::from_static_texture(
                Id::new(),
                Default::default(),
                (x, 0.0),
                TestTexture,
                1,
                Transform::Normal,
                None,
                None,
                None,
                Some(vec![Rectangle::from_size(TestTexture.size())]),
                Kind::Unspecified,
            );
            fully_covered(bounds, &opaque_pixels([texture], scale, bounds))
        };
        assert!(!covered(0.0, Scale::from(1.0)));
        assert!(covered(0.0, scale));
        assert!(!covered(-1.0, scale));
    }

    #[test]
    fn unlock_waits_for_a_fresh_cover_even_if_the_set_will_be_unchanged() {
        assert_eq!(current_reason(Reason::Locked, 3, 4), Some(Reason::Locked));
        assert_eq!(current_reason(Reason::Covered, 3, 4), None);
        assert_eq!(current_reason(Reason::Covered, 4, 4), Some(Reason::Covered));
        assert_eq!(current_reason(Reason::Exposed, 4, 4), Some(Reason::Exposed));
        for other in [Reason::Covered, Reason::OutputOff, Reason::Locked] {
            assert_eq!(merge(None, Some(other)), None);
            assert_eq!(merge(Some(other), None), None);
        }
        assert_eq!(merge(None, Some(Reason::Exposed)), Some(Reason::Exposed));
    }

    fn cover(geometry: Rect, alpha: f32) -> SceneElement<GlesRenderer> {
        SceneElement::Sentinel(SolidColorRenderElement::new(
            Id::new(),
            geometry,
            CommitCounter::default(),
            [0.0, 0.0, 0.0, alpha],
            Kind::Unspecified,
        ))
    }

    #[test]
    fn a_windows_opaque_regions_must_fill_the_area() {
        let output = rect(0, 0, 200, 100);
        let hidden = |elements: &[SceneElement<GlesRenderer>]| {
            fully_covered(output, &opaque_pixels(elements, Scale::from(1.0), output))
        };
        assert!(hidden(&[cover(output, 1.0)]));
        assert!(!hidden(&[cover(rect(1, 0, 200, 100), 1.0)]));
        assert!(!hidden(&[]));
        assert!(!hidden(&[cover(output, 0.99)]));
        assert!(hidden(&[
            cover(rect(0, 0, 200, 25), 1.0),
            cover(rect(0, 25, 200, 75), 1.0)
        ]));
    }

    #[test]
    fn display_and_lock_reasons_hide_and_restore_without_new_pixels() {
        let state = |locked, blanked, off, parked| {
            LayerVisibility::new(output_reason(
                locked, blanked, off, parked, true, false, false,
            ))
        };
        let exposed = state(false, false, false, false);
        for (hidden, reason) in [
            (state(true, false, false, false), Reason::Locked),
            (state(false, true, false, false), Reason::Blanked),
            (state(false, false, true, false), Reason::OutputOff),
            (state(false, false, false, true), Reason::Parked),
        ] {
            assert_eq!(
                [exposed.visible, hidden.visible, exposed.visible],
                [true, false, true]
            );
            assert_eq!(hidden.reason, reason);
        }
    }

    #[test]
    fn a_surface_visible_on_either_output_is_visible_overall() {
        let reason = |covered| output_reason(false, false, false, false, true, false, covered);
        for outputs in [[true, false], [false, true]] {
            assert_eq!(outputs.into_iter().map(reason).max(), Some(Reason::Exposed));
        }
        assert_eq!(
            [true, true].into_iter().map(reason).max(),
            Some(Reason::Covered)
        );
    }
}
