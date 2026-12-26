// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Per-window scene assembly.
//!
//! We do **not** use smithay's `Window::render_elements()` for the toplevel. We render the
//! toplevel surface tree natively (`render_elements_from_surface_tree`) and then place it into
//! the window's compositor-decided **slot** using smithay's own element utils
//! (`RescaleRenderElement` + `RelocateRenderElement` + `CropRenderElement`):
//! - the window's **geometry** is aspect-fit into the slot (never stretched), centered, and
//!   **cropped** to the slot so nothing spills out; a black letterbox fills the rest;
//! - **subsurfaces** scale/position with the toplevel (default) — they don't shrink it;
//! - **popups** get the *same* fit transform (so they sit at proprietary places within the
//!   surface, not the raw slot) but are cropped to the **output**, not the slot, so they may
//!   extend past the window. Popups never change the window's size.
//!
//! The camera (pan/zoom/scale) is applied by composing it into the rescale factor and the
//! relocate point (see `TRANSFORM.md`): a world point projects to physical via `Transform`,
//! and `physical = world*scale*zoom + (center - cam*zoom*scale)`. Input (`hit.rs`) inverts the
//! same fit. See `slot`/`Fit` and the authoritative-sizing plan.

use crate::camera::transform::translate::fit::{WindowFit, window_fit};
use crate::camera::transform::translate::slot;
use crate::camera::transform::translate::transform::{Context as XformCtx, Transform};
use crate::scene::identity::SolidBank;
use crate::state::CoordinateTrait;
use crate::state::Loop;
use crate::window::draw::element::{ClampOpaque, ElementWindowSurface, RawElement as Element};
use crate::window::draw::occlude::{Drawn, Occluders};
use crate::window::interface::draw::visible::DrawWindow;
use crate::window::interface::record::window::LoopWindow;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::utils::{
    CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, SurfaceView};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::utils::bbox_from_surface_tree;
use smithay::desktop::{PopupKind, PopupManager, Window};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor::{SurfaceData, with_states};
use smithay::wayland::seat::WaylandFocus;

/// Per-window slot bank for the letterbox bars. A NEWTYPE, not a bare
/// `SolidBank`: `UserDataMap` is keyed by type, and the decoration crate stores
/// its own bank on the same window — unwrapped, the two would share slots.
/// Named `...Bars` because `scene` locally aliases `LetterboxMode as Letterbox`.
#[derive(Default)]
struct LetterboxBars(SolidBank);

/// The captured pass's bars (see `decor::render::Pass`): a capture draws the
/// same window at its own origin, so sharing the presented bank would move its
/// rects, and bump its commits, every frame both are drawn.
#[derive(Default)]
struct CapturedLetterboxBars(SolidBank);

/// Read a surface's [`SurfaceView`] (src crop / dst size / subsurface offset), if mapped.
fn view_of(states: &SurfaceData) -> Option<SurfaceView> {
    states
        .data_map
        .get::<RendererSurfaceStateUserData>()
        .and_then(|m| m.lock().ok().and_then(|g| g.view()))
}

/// Logical `dst` size of a (popup) surface, used to keep IME popups fully on-screen.
fn popup_dst(surface: &WlSurface) -> Option<Size<i32, Logical>> {
    with_states(surface, view_of).map(|v| v.dst)
}

fn project_point(ctx: XformCtx, x: f64, y: f64) -> Point<i32, Physical> {
    let t: Transform = ((x, y), ctx).into();
    t.into()
}

/// Project a world rect to physical by its **corners** — each corner rounded once — so an edge at
/// a fixed world coordinate lands at a fixed screen coordinate. Projecting `loc` then adding a
/// separately-rounded `size*zoom` makes `round(left) + round(width)` wobble ±1px even when the
/// world right edge is constant (the resize-from-left jitter). The decoration projects the slot
/// the same way (`bound::calculate`), so content crop and border track each other exactly.
fn project_rect(ctx: XformCtx, x: f64, y: f64, w: f64, h: f64) -> Rectangle<i32, Physical> {
    let tl = project_point(ctx, x, y);
    let br = project_point(ctx, x + w, y + h);
    Rectangle::new(tl, Size::from((br.x - tl.x, br.y - tl.y)))
}

/// The pane being drawn (`render_target`) in output-physical space; the whole
/// output when unset (full-output render).
fn pane_rect(state: &Loop, ctx: XformCtx, size: Size<i32, Physical>) -> Rectangle<i32, Physical> {
    state
        .inner
        .render_target
        .map(|rt| {
            Rectangle::new(
                Point::from((
                    (rt.origin_logical.0 * ctx.scale).round() as i32,
                    (rt.origin_logical.1 * ctx.scale).round() as i32,
                )),
                Size::from((
                    rt.size_physical.0.round() as i32,
                    rt.size_physical.1.round() as i32,
                )),
            )
        })
        .unwrap_or(Rectangle::new(Point::from((0, 0)), size))
}

/// How far off a pane a window may sit and still count as being on it for
/// `xdg_toplevel.suspended` — world-logical units, scaled to physical by the
/// viewport scale.
///
/// Nothing renders in this band; a window past the frustum draws no pixels at all,
/// decorations and popups included, because the cull returns before either. It exists
/// only so a window parked just past the edge is not told to stop repainting when the
/// smallest pan brings it back — the same bargain `FRACTIONAL_GRACE_RANGE` makes for
/// scale, at a radius sized for a state whose recovery costs a client a full repaint
/// rather than a buffer re-scale.
///
/// Unconditional, unlike `FRACTIONAL_GRACE_RANGE`, which only applies under the "full"
/// invisible-window strategy: a scale published early is an optimisation, and telling a
/// window it is not being repainted when it is about to be is a correctness question.
const SUSPEND_GRACE: f64 = 512.0;

/// Where a window's slot lands on the pane being drawn.
enum Placed {
    /// On screen here. `reach` is the projected slot grown by the window's
    /// server-side chrome on each side, `slot` the slot alone, both re-clipped
    /// to the pane (the re-clip is what still lets a pane-filling window be
    /// occluded at all).
    On {
        reach: Rectangle<i32, Physical>,
        slot: Rectangle<i32, Physical>,
    },
    /// Degenerate size — nothing committed yet. Draw it; there is no rect to
    /// cull against or to occlude with.
    Unsized,
    /// Entirely off this pane. `true` when it is nonetheless inside
    /// [`SUSPEND_GRACE`] of it, which draws nothing but holds off `suspended`.
    Off { near: bool },
}

/// The compositor-decided slot — the SAME derivation the fit and `crop_slot`
/// below use. The culls have to agree with it exactly: the whole reason a
/// covered window may be skipped is that the slot bounds everything it can ever
/// draw, and a rect derived any other way does not carry that guarantee.
///
/// `None` means no slot has been decided, which sends the fit down the native
/// fallback — content rendered at the client's own location with no crop. So the
/// caller treats it as `Unsized` and culls nothing: there is no bound to rely on.
fn slot_size_of(window: &Window) -> Option<Size<i32, Logical>> {
    slot::expected_size(window)
}

fn placed_on(state: &mut Loop, window: &Window, size: Size<i32, Physical>) -> Placed {
    let Some(loc) = state.inner.space_state().state.element_location(window) else {
        return Placed::Off { near: false };
    };
    let Some(sz) = slot_size_of(window) else {
        return Placed::Unsized;
    };
    if sz.w <= 0 || sz.h <= 0 {
        return Placed::Unsized;
    }
    let ctx = state.viewport_context();
    // Mirrors `crop_slot`'s projection below, so cull and crop agree.
    let rect = project_rect(ctx, loc.x as f64, loc.y as f64, sz.w as f64, sz.h as f64);
    let pane = pane_rect(state, ctx, size);
    // Server-side chrome reaches outside the slot (the titlebar above it): a
    // slot just off the pane may still show its titlebar, and a covered slot
    // may not cover its titlebar. Both culls run on the slot grown by it.
    let chrome = (decor::window::margin(window) * ctx.scale).ceil() as i32;
    let reach = Rectangle::new(
        Point::from((rect.loc.x - chrome, rect.loc.y - chrome)),
        Size::from((rect.size.w + chrome * 2, rect.size.h + chrome * 2)),
    );
    if !reach.overlaps(pane) {
        // Same rect against the pane grown by the suspend grace band. Only the
        // `suspended` state reads this; nothing here draws.
        let grace = (SUSPEND_GRACE * ctx.scale).ceil() as i32;
        let near = rect.overlaps(Rectangle::new(
            Point::from((pane.loc.x - grace, pane.loc.y - grace)),
            Size::from((pane.size.w + grace * 2, pane.size.h + grace * 2)),
        ));
        return Placed::Off { near };
    }
    // The chrome per side, exactly. No uniform pad: the selection border is
    // never drawn (`window.decoration.element`), and padding every side would
    // mean a covered window could never be found covered by an occluder of its
    // own size, since an opaque window deposits only its content rect.
    let side = |v: f32| (v as f64 * ctx.scale).ceil() as i32;
    let (left, top, right, bottom) = decor::window::extents(window).map_or((0, 0, 0, 0), |e| {
        (side(e.left), side(e.top), side(e.right), side(e.bottom))
    });
    let grown = Rectangle::new(
        Point::from((rect.loc.x - left, rect.loc.y - top)),
        Size::from((rect.size.w + left + right, rect.size.h + top + bottom)),
    );
    Placed::On {
        reach: grown.intersection(pane).unwrap_or(rect),
        slot: rect.intersection(pane).unwrap_or(rect),
    }
}

fn has_popup(window: &Window) -> bool {
    window.wl_surface().is_some_and(|s| {
        PopupManager::popups_for_surface(s.as_ref())
            .next()
            .is_some()
    })
}

/// True when the root surface is opaque over its whole `dst` — an alpha-free
/// buffer, or a client-declared opaque region that covers it. Subsurfaces are
/// not walked: they can only ADD opacity, so ignoring them errs toward drawing.
fn surface_opaque(surface: &WlSurface) -> bool {
    with_states(surface, |s| {
        let Some(view) = view_of(s) else { return false };
        let Some(m) = s.data_map.get::<RendererSurfaceStateUserData>() else {
            return false;
        };
        let Ok(g) = m.lock() else { return false };
        // An alpha-free buffer (XRGB shm, an opaque dmabuf fourcc) is opaque over
        // everything it draws, region or none: most clients declare no opaque
        // region (weston-simple-shm, XRGB, does not), so the format counts.
        // `buffer_has_alpha` never answers `false` for a format with alpha;
        // `None` (unknown type) falls through to the region test.
        if g.buffer().is_some_and(|buffer| {
            smithay::backend::renderer::buffer_has_alpha(buffer) == Some(false)
        }) {
            return true;
        }
        let dst = Rectangle::from_size(view.dst);
        g.opaque_regions()
            .is_some_and(|r| r.iter().any(|o| o.contains_rect(dst)))
    })
}

/// Apply the fit transform to a native surface element: force a fixed geometry (so the result
/// is independent of the scale the render path queries with), rescale about origin, relocate,
/// crop. The native element must have been created at scale `force_scale`. `rescale` folds in
/// the camera zoom (and fit scale); `reloc` is the camera-projected target; `crop` is the
/// camera-projected clip rect (the slot for content, the output for popups).
fn fit_wrap<R>(
    inner: WaylandSurfaceRenderElement<R>,
    force_scale: f64,
    bundle_owned: bool,
    rescale: Scale<f64>,
    reloc: Point<i32, Physical>,
    crop: Rectangle<i32, Physical>,
    screen: Size<i32, Physical>,
) -> Option<Element<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Texture + Clone + Send + 'static,
{
    let forced = ElementWindowSurface {
        inner,
        zoom: force_scale,
        bundle_owned,
    };
    let r = RescaleRenderElement::from_element(forced, Point::from((0, 0)), rescale);
    let l = RelocateRenderElement::from_element(r, reloc, Relocate::Relative);
    let c = CropRenderElement::from_element(l, Scale::from(force_scale), crop)?;
    Some(Element::WindowFit(ClampOpaque {
        inner: c,
        screen,
        bundle_owned,
    }))
}

/// Shared clip decision for undecorated/CSD content; SSD supplies its outer
/// frame through the same `decor::clip::Clipped` element below.
fn content_clip(
    rect: Rectangle<i32, Physical>,
    radius: f32,
    enabled: bool,
    constrained: bool,
) -> Option<decor::clip::Clip> {
    decor::window::content_rounds(radius, enabled, constrained)
        .then_some(decor::clip::Clip { rect, radius })
}

#[test]
fn floating_csd_content_rounds_but_constrained_and_square_do_not() {
    let rect = Rectangle::new((20, 30).into(), (640, 480).into());
    let clip = content_clip(rect, 16.0, true, false).unwrap();
    assert_eq!(clip.rect, rect);
    assert_eq!(clip.radius, 16.0);
    assert!(content_clip(rect, 16.0, true, true).is_none());
    assert!(content_clip(rect, 0.0, true, false).is_none());
    assert!(content_clip(rect, 16.0, false, false).is_none());
}

pub fn scene<R>(
    state: &mut Loop,
    renderer: &mut R,
    size: Size<i32, Physical>,
    window: &Window,
    context: &crate::canvas::draw::context::Context,
    occluders: &Occluders,
) -> (Vec<crate::window::draw::element::Element<R>>, Drawn)
where
    // SceneDispatch: the chrome's client corner clip compiles and drives its
    // texture program through it (decor `clip`).
    R: Renderer + ImportAll + ImportMem + dispatcher::frame::SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    if !visual_of(window).visible {
        return (Vec::new(), Drawn::default());
    }
    // viud: no shader bundle composites windows (compositor.pipeline is cut),
    // so the engine always draws and occludes them itself.
    // Windows inside an active capture region must keep rendering (and getting
    // frame callbacks / presentation feedback) even when culled — the capture
    // force-set overrides every visibility gate below.
    let force_capture = window
        .uuid()
        .map(|id| {
            state
                .inner
                .kernel
                .get(&crate::driver::capture::base::CAPTURE)
                .force_set
                .contains(&id)
        })
        .unwrap_or(false);

    // Skip drawing windows with their groups collapsed.
    if !force_capture && !window.visible(state) {
        return (vec![], Drawn::default());
    }
    let mut drawn = Drawn {
        on_pane: true,
        visible: true,
        on_pane_awake: true,
        culled_reach: None,
        opaque: Vec::new(),
    };
    if !force_capture && !visual_of(window).transformed() {
        match placed_on(state, window, size) {
            // Frustum cull: a window whose slot projects outside the pane being
            // drawn contributes nothing — skip its whole scene (surface-tree
            // walk, decorations, fit) and keep it out of BOTH sets.
            //
            // `near` is the one thing that survives the cull: it draws nothing, it
            // just stops the window being told to suspend while it sits a nudge off
            // the edge.
            Placed::Off { near } => {
                return (
                    vec![],
                    Drawn {
                        on_pane_awake: near,
                        ..Drawn::default()
                    },
                );
            }
            Placed::Unsized => {}
            // Occlusion cull: fully covered by opaque windows already drawn in
            // front of it. `on_pane` stays set — the window is still on screen,
            // one move away from being revealed with no pan to hide a
            // fractional-scale republish behind, so it keeps its real scale.
            //
            // The SLOT is the right thing to test, and it is sufficient. Content
            // crops to it, the letterbox fill is exactly it, and the slot is the
            // compositor's decision — so a client that answers a configure with
            // a corrected buffer lands inside the same rect. Whether bars are
            // showing changes nothing about what is covered.
            //
            // The two things that do escape the slot are handled: server-side
            // chrome frames it from outside, which `reach` grows by, and popups
            // crop to the OUTPUT, so a window holding one is exempt outright.
            Placed::On { reach, slot } => {
                // Content covered while its chrome still shows: the
                // window is drawn, since its titlebar is on screen, but its content
                // contributed no pixels, so it is occluded for frame callbacks,
                // presentation and the occlusion report, which are decided on
                // the content alone.
                if reach != slot
                    && occluders.hidden(slot)
                    && !occluders.hidden(reach)
                    && !has_popup(window)
                {
                    drawn.visible = false;
                }
                if occluders.hidden(reach) && !has_popup(window) {
                    // The one exit where the flags disagree — the neighbours above
                    // return `Drawn::default()`, all false.
                    //
                    // `on_pane_awake` stays TRUE, which is where this parts company with the
                    // protocol's own worked example for `suspended`. Occlusion here is
                    // not a mode the user entered: the occluder is a sibling window on
                    // a pannable canvas, and it moves, closes or is scrolled off in one
                    // frame with nothing to announce it. Telling the covered window to
                    // stop repainting buys one window's frames and pays for them with a
                    // stale frame on every reveal, since it has to be configured, then
                    // render, then commit before it can show anything.
                    return (
                        vec![],
                        Drawn {
                            on_pane: true,
                            visible: false,
                            on_pane_awake: true,
                            culled_reach: Some(reach),
                            opaque: Vec::new(),
                        },
                    );
                }
            }
        }
    }
    let bound =
        crate::window::interface::draw::bound::calculate(state, renderer, size, window, context);

    let ctx = state.viewport_context();
    let elem_loc = state
        .inner
        .space_state()
        .state
        .element_location(window)
        .unwrap_or_default();
    // Decoration borders (computed; pushed after popups so popups sit on top).
    let decoration = crate::window::decoration::element::scene::scene(
        state, renderer, size, window, context, &bound,
    );
    let (elements, opaque) = window_elements(
        renderer,
        size,
        window,
        WindowPlacement {
            ctx,
            elem_loc,
            slot_size: slot_size_of(window),
            crop_output: if visual_of(window).transformed() {
                Rectangle::new(
                    (-536870911, -536870911).into(),
                    (1073741822, 1073741822).into(),
                )
            } else {
                pane_rect(state, ctx, size)
            },
        },
        decoration,
        decor::render::Pass::Presented,
    );
    drawn.opaque = if visual_of(window).opacity < 1.0 || visual_of(window).transformed() {
        Vec::new()
    } else {
        opaque
    };
    let pane = pane_rect(state, ctx, size);
    let (mut elements, crop) = crop_elements(elements, window, ctx, elem_loc, size, pane);
    if let Some(uuid) = window.uuid() {
        let visual = visual_of(window);
        let centre = window.geometry().size.to_f64();
        let anchor = project_point(
            ctx,
            elem_loc.x as f64
                + visual.scale.anchor.x
                + (centre.w / 2.0 - visual.scale.anchor.x) * visual.scale.factor
                + visual.translate.x,
            elem_loc.y as f64
                + visual.scale.anchor.y
                + (centre.h / 2.0 - visual.scale.anchor.y) * visual.scale.factor
                + visual.translate.y,
        );
        super::super::ghost::retain(
            renderer,
            uuid,
            state.inner.render_output.as_deref().unwrap_or_default(),
            state.inner.render_target.map(|rt| rt.slot),
            pane,
            anchor,
            ctx.scale * ctx.camera_zoom,
            &mut elements,
        );
    }
    if let Some(crop) = crop {
        drawn.opaque = drawn
            .opaque
            .into_iter()
            .filter_map(|r| r.intersection(crop))
            .collect();
    }
    (elements, drawn)
}

struct WindowPlacement {
    ctx: XformCtx,
    elem_loc: Point<i32, Logical>,
    slot_size: Option<Size<i32, Logical>>,
    crop_output: Rectangle<i32, Physical>,
}

pub type WindowCapture<R> = (
    Vec<crate::window::draw::element::Element<R>>,
    Size<i32, Physical>,
);
pub type FramedWindowCapture<R> = (
    Vec<crate::window::draw::element::Element<R>>,
    Size<i32, Physical>,
    Rectangle<i32, Physical>,
);

/// The same content/chrome assembly for presentation and window-local captures.
fn window_elements<R>(
    renderer: &mut R,
    size: Size<i32, Physical>,
    window: &Window,
    placement: WindowPlacement,
    decoration: Vec<SolidColorRenderElement>,
    pass: decor::render::Pass,
) -> (Vec<Element<R>>, Vec<Rectangle<i32, Physical>>)
where
    R: Renderer + ImportAll + ImportMem + dispatcher::frame::SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    let WindowPlacement {
        ctx,
        elem_loc,
        slot_size,
        crop_output,
    } = placement;
    let opacity = visual_of(window).opacity as f32;
    let bundle_owned = false;
    let output_scale = ctx.scale * ctx.camera_zoom;
    let zoom = ctx.camera_zoom;
    let gloc = window.geometry().loc;
    let mut elements: Vec<Element<R>> = Vec::new();
    let root_surface: Option<WlSurface> = window.wl_surface().map(|c| c.into_owned());

    let Some(root_surface) = root_surface else {
        elements.extend(decoration.into_iter().map(Element::SolidBox));
        return (elements, Vec::new());
    };
    let Some(root_view) = with_states(&root_surface, view_of) else {
        elements.extend(decoration.into_iter().map(Element::SolidBox));
        return (elements, Vec::new());
    };

    let render_native = |renderer: &mut R,
                         out: &mut Vec<Element<R>>,
                         surface: &WlSurface,
                         loc: Point<i32, Physical>| {
        let native: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
            renderer,
            surface,
            loc,
            Scale::from(output_scale),
            opacity,
            Kind::Unspecified,
        );
        out.extend(native.into_iter().map(|inner| {
            Element::Window(ClampOpaque {
                inner: ElementWindowSurface {
                    inner,
                    zoom: output_scale,
                    bundle_owned,
                },
                screen: size,
                bundle_owned,
            })
        }));
    };

    let Some(slot_size) = slot_size.filter(|s| s.w > 0 && s.h > 0) else {
        // Native fallback: toplevel + popups at the standard render location, no fit.
        let render_at = project_point(
            ctx,
            (elem_loc.x - gloc.x) as f64,
            (elem_loc.y - gloc.y) as f64,
        );
        for (popup, location) in PopupManager::popups_for_surface(&root_surface) {
            let pg = popup.geometry().loc;
            let mut pl = project_point(
                ctx,
                (elem_loc.x + location.x - pg.x) as f64,
                (elem_loc.y + location.y - pg.y) as f64,
            );
            if matches!(&popup, PopupKind::InputMethod(_)) {
                // IME popups render at a CONSTANT readable size (screen scale, no zoom); position
                // still tracks the caret. Clamped to the output since this path has no fit/crop.
                if let Some(sz) = popup_dst(popup.wl_surface()) {
                    let pw = (sz.w as f64 * ctx.scale).round() as i32;
                    let ph = (sz.h as f64 * ctx.scale).round() as i32;
                    pl.x = pl.x.clamp(0, (size.w - pw).max(0));
                    pl.y = pl.y.clamp(0, (size.h - ph).max(0));
                }
                let native: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
                    renderer,
                    popup.wl_surface(),
                    pl,
                    Scale::from(ctx.scale),
                    opacity,
                    Kind::Unspecified,
                );
                elements.extend(native.into_iter().map(|inner| {
                    Element::Window(ClampOpaque {
                        inner: ElementWindowSurface {
                            inner,
                            zoom: ctx.scale,
                            bundle_owned,
                        },
                        screen: size,
                        bundle_owned,
                    })
                }));
                continue;
            }
            render_native(renderer, &mut elements, popup.wl_surface(), pl);
        }
        elements.extend(decoration.into_iter().map(Element::SolidBox));
        render_native(renderer, &mut elements, &root_surface, render_at);
        return (elements, Vec::new());
    };

    // ── Fitted path ─────────────────────────────────────────────────────────────────
    // Shared fit decision (margin-fill vs letterbox; see `fit::window_fit`).
    // A resize is in flight → stretch the geometry to fill the slot until the client commits the
    // new size, so the window follows the cursor continuously (identity once it catches up).
    let stretch = slot::resize_stretching(window, window.geometry().size);
    let fit = window_fit(
        elem_loc,
        window.geometry(),
        root_view.dst,
        slot_size,
        stretch,
    );
    let WindowFit {
        fit_sx,
        fit_sy,
        fit_surf,
        ref_size,
        cover: _,
    } = fit;
    let (fit_surf_x, fit_surf_y) = fit_surf;

    let rescale = Scale::from((fit_sx * zoom, fit_sy * zoom));
    let reloc = project_point(ctx, fit_surf_x, fit_surf_y);
    let crop_slot = project_rect(
        ctx,
        elem_loc.x as f64,
        elem_loc.y as f64,
        slot_size.w as f64,
        slot_size.h as f64,
    );
    // When rendering a split/floating viewport pane, clamp content + popups to the
    // pane's physical rect so a window near the pane edge can't bleed into the
    // neighbour pane. Full-output render (no render target) → the whole output.
    let crop_slot = crop_slot.intersection(crop_output).unwrap_or_default();

    // Popups (front): positioned in the SAME fit frame as the content so they stick to the
    // rendered window content, not the raw slot. The mapping itself lives in
    // `fit::popup_offset` — ONE definition, because `hit.rs` must resolve a pointer through
    // exactly the same frame or a click lands where the menu is not drawn. Cropped to the
    // **output** so a popup may extend past the window; popups never resize the toplevel.
    let geom_rect = window.geometry();
    for (popup, location) in PopupManager::popups_for_surface(&root_surface) {
        let off = crate::camera::transform::translate::fit::popup_offset(
            &fit,
            geom_rect,
            location,
            popup.geometry().loc,
        );
        let off_x = off.x * ctx.scale;
        let off_y = off.y * ctx.scale;
        if matches!(&popup, PopupKind::InputMethod(_)) {
            // IME candidate popups: the anchor POSITION still tracks the caret through the camera
            // (`reloc + off*rescale`, so it follows pan/zoom), but the SIZE is held constant —
            // rendered at screen scale with `rescale = 1` (no zoom, no window fit) so the list
            // stays a readable size at any zoom, mirroring the screen-space selection UI. Then
            // clamped to the output at that constant size so it never spills off-screen. xdg
            // popups (below) keep scaling with the pannable world.
            let mut ax = reloc.x as f64 + off_x * rescale.x;
            let mut ay = reloc.y as f64 + off_y * rescale.y;
            if let Some(sz) = popup_dst(popup.wl_surface()) {
                let fw = sz.w as f64 * ctx.scale;
                let fh = sz.h as f64 * ctx.scale;
                ax = ax.clamp(0.0, (size.w as f64 - fw).max(0.0));
                ay = ay.clamp(0.0, (size.h as f64 - fh).max(0.0));
            }
            let anchor = Point::from((ax.round() as i32, ay.round() as i32));
            let native: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
                renderer,
                popup.wl_surface(),
                Point::from((0, 0)),
                Scale::from(ctx.scale),
                opacity,
                Kind::Unspecified,
            );
            for inner in native {
                if let Some(e) = fit_wrap(
                    inner,
                    ctx.scale,
                    bundle_owned,
                    Scale::from((1.0, 1.0)),
                    anchor,
                    crop_output,
                    size,
                ) {
                    elements.push(e);
                }
            }
            continue;
        }
        let native: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
            renderer,
            popup.wl_surface(),
            Point::from((off_x.round() as i32, off_y.round() as i32)),
            Scale::from(ctx.scale),
            opacity,
            Kind::Unspecified,
        );
        for inner in native {
            if let Some(e) = fit_wrap(
                inner,
                ctx.scale,
                bundle_owned,
                rescale,
                reloc,
                crop_output,
                size,
            ) {
                elements.push(e);
            }
        }
    }

    // Decoration borders.
    elements.extend(decoration.into_iter().map(Element::SolidBox));

    // Server-side chrome (decor) around the slot as drawn: the titlebar
    // band and border strips in front of the content (they never overlap it),
    // the shadow behind everything of this window (pushed last, below). Empty
    // for a window without server-side decorations.
    let chrome = decor::render::elements(
        renderer,
        window,
        project_rect(
            ctx,
            elem_loc.x as f64,
            elem_loc.y as f64,
            slot_size.w as f64,
            slot_size.h as f64,
        ),
        slot_size,
        output_scale,
        crop_output,
        pass,
        opacity,
    );
    elements.extend(chrome.front.into_iter().map(Element::Chrome));

    // Toplevel content: native at (0,0) @ ctx.scale, then fitted + cropped to the slot.
    let native: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
        renderer,
        &root_surface,
        Point::from((0, 0)),
        Scale::from(ctx.scale),
        opacity,
        Kind::Unspecified,
    );
    // The existing texture clip also covers CSD clients (including foreign
    // clients). Use the full projected slot, before the pane crop, so crossing
    // a pane boundary cannot create a new rounded corner inside the window.
    let clip = chrome.clip.or_else(|| {
        let theme = decor::window::installed()?;
        content_clip(
            project_rect(
                ctx,
                elem_loc.x as f64,
                elem_loc.y as f64,
                slot_size.w as f64,
                slot_size.h as f64,
            ),
            theme.deco.metrics.corner_radius * zoom as f32 * ctx.scale as f32,
            theme.clip_floating,
            decor::window::constrained(window) || window.is_fullscreen(),
        )
    });
    let clip_program = clip.and_then(|_| decor::clip::program(renderer));
    for inner in native {
        if let Some(e) = fit_wrap(
            inner,
            ctx.scale,
            bundle_owned,
            rescale,
            reloc,
            crop_slot,
            size,
        ) {
            elements.push(match (e, clip) {
                (Element::WindowFit(fit), Some(clip)) => Element::WindowFitClipped(
                    decor::clip::Clipped::new(fit, clip_program.clone(), clip),
                ),
                (e, _) => e,
            });
        }
    }

    // The content's own rect, projected by its CORNERS exactly like `crop_slot`
    // so both land on the same lattice. That is what makes the subtraction below
    // exact: when the fit covers the slot the two rects are equal and the
    // remainder is empty, with no epsilon anywhere. The `- ref_loc * fit_s` inside
    // `fit_surf` cancels against `ref_loc`, so this is the same expression in
    // every fit regime (see `fit::window_fit`); `hit.rs` derives it identically.
    let content = project_rect(
        ctx,
        elem_loc.x as f64 + (slot_size.w as f64 - ref_size.w as f64 * fit_sx) / 2.0,
        elem_loc.y as f64 + (slot_size.h as f64 - ref_size.h as f64 * fit_sy) / 2.0,
        ref_size.w as f64 * fit_sx,
        ref_size.h as f64 * fit_sy,
    );

    // Opaque black behind the content: the letterbox BARS, which are the slot
    // minus the content. Nothing is drawn under content that is about to cover
    // it, so a translucent client is never silently backed with black.
    // `subtract_rect` returns nothing when the fit covers the slot, so it also
    // replaces the "does it fill?" test that used to gate this.
    //
    // A resize in flight is the same expression, not a special case. `stretch`
    // fits the geometry to exactly fill the slot, so the remainder is empty and
    // no black is painted — which is the point: the full-slot backstop this used
    // to paint showed through every translucent window for the whole drag. It
    // still covers the slot when the geometry is degenerate (nothing committed
    // yet), which is the blank-commit gap the backstop was for.
    //
    // The bundle's `letterbox` policy is INERT: every case takes the bars arm.
    // The manifest field still parses and `policy` is still resolved per world,
    // so re-enabling suppression is uncommenting the arms below. It is off
    // because both suppressing modes existed to escape the full-slot backstop,
    // and with that gone a bundle asking for them gets a worse result than the
    // shared arm already gives it.
    // viud: no shader bundle, so the letterbox policy is always the bars arm.
    let bars: Vec<Rectangle<i32, Physical>> = crop_slot.subtract_rect(content);
    // Per-window bank (see `scene.identity`), separate from the decoration crate's
    // — distinct types in the window's user data, so borders and bars never collide.
    // `subtract_rect` returns a stable order for a stable fit, so slot `i` keeps
    // meaning the same bar; a fit change reshuffles at most a few, which costs one
    // frame of extra damage rather than every frame of it.
    let data = window.user_data();
    let letterbox = match pass {
        decor::render::Pass::Presented => &data.get_or_insert(LetterboxBars::default).0,
        decor::render::Pass::Captured => &data.get_or_insert(CapturedLetterboxBars::default).0,
    };
    for (slot, rect) in bars.iter().enumerate() {
        elements.push(Element::SolidBox(letterbox.solid(
            slot,
            *rect,
            [0.0, 0.0, 0.0, opacity],
        )));
    }

    // Deposit exactly what is opaque — no slack, because the bars are literally
    // the rects just painted at alpha 1.0. The content region joins them only
    // when the client's buffer has no alpha; the two then tile `crop_slot`, so an
    // opaque client in a letterbox still hides the whole slot. A translucent one
    // now hides only the bars, which is the truth and was not expressible while
    // this was a single rect.
    // A drawable the BUNDLE composites is not an occluder, whatever its pixels
    // are. `Own::covers` states both halves — the engine must "neither blit it nor
    // treat it as covering what is behind it" — and only the first half was
    // implemented, in `ClampOpaque::opaque_regions`. This is the second.
    //
    // Depositing anyway culled the window BEHIND one the bundle had moved: the cull
    // returns before the scene is built, so that window produced no element, never
    // reached the world set, and the bundle could not draw it either. It came back
    // only where some other window happened to damage the same pixels.
    //
    // Losing the deposit costs at most a redundant draw (see the module docs); the
    // bars are still painted, they simply stop culling.
    let mut opaque = if bundle_owned { Vec::new() } else { bars };
    if !bundle_owned
        // The shader removes corner pixels even from an opaque client.
        // Let the element's rounded opaque regions handle these windows;
        // depositing the square slot here can cull content behind a corner.
        && clip.is_none()
        && surface_opaque(&root_surface)
        && let Some(opaque_content) = content.intersection(crop_slot)
    {
        opaque.push(opaque_content);
    }

    elements.extend(chrome.back.into_iter().map(Element::Chrome));
    (elements, opaque)
}

/// Fence a queued capture against the live registry just like comp.window.*.
pub fn capture_window(
    state: &Loop,
    id: u64,
    generation: u64,
) -> Result<Window, surfaces::WindowTargetError> {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    let record = state
        .inner
        .comp
        .registry
        .resolve_window_target(id, Some(generation))?;
    crate::comp::window_for_handle(
        &state.inner.comp,
        state.inner.all_world_spaces(),
        record.handle(),
    )
    .ok_or(surfaces::WindowTargetError::NotMapped)
}

/// Require a current, non-empty window permitted by visual policy, in any space.
pub fn thumbnail_window(
    state: &Loop,
    target: comp_model::capture::CaptureWindow,
) -> Result<Window, comp_model::reply::ControlReply> {
    let window = capture_window(state, target.id, target.generation).map_err(|error| {
        comp_model::reply::ControlReply::WindowTarget {
            id: target.id,
            error,
        }
    })?;
    thumbnail_size(window.geometry().size)?;
    if let Some(size) = slot_size_of(&window) {
        thumbnail_size(size)?;
    }
    // DrawWindow::visible also includes minimisation and workspace membership.
    // A preview retains the explicit visual-policy gate, independent of those.
    if !state
        .inner
        .comp
        .visually_visible(surfaces::SurfaceId(target.id))
    {
        return Err(comp_model::reply::ControlReply::refused(
            "not_visible",
            serde_json::json!({"window":{"id":target.id,"generation":target.generation}}),
        ));
    }
    crate::window::draw::thumbnail::captured(&window);
    Ok(window)
}

fn thumbnail_size(size: Size<i32, Logical>) -> Result<(), comp_model::reply::ControlReply> {
    if size.w <= 0 || size.h <= 0 {
        return Err(comp_model::reply::ControlReply::refused(
            "capture_failed",
            serde_json::json!({"message":"zero-sized thumbnail source"}),
        ));
    }
    Ok(())
}

#[test]
fn thumbnail_admission_refuses_empty_dimensions() {
    // wl_shm rejects zero-sized buffers, so test the admission guard directly.
    for size in [(0, 0), (0, 5), (5, 0)] {
        let reply = thumbnail_size(size.into()).unwrap_err().wire_json();
        assert_eq!(reply["error"], "capture_failed");
        assert_eq!(reply["message"], "zero-sized thumbnail source");
    }
    assert!(thumbnail_size((1, 1).into()).is_ok());
}

/// A single window at output scale, independent of its viewport and occlusion.
/// The content slot, server-side frame and owned popup trees define its physical
/// extent; an outlying popup is included without fitting the window to a monitor.
pub fn capture<R>(renderer: &mut R, window: &Window, scale: f64) -> Result<WindowCapture<R>, String>
where
    R: Renderer + ImportAll + ImportMem + dispatcher::frame::SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    capture_framed(renderer, window, scale).map(|(elements, size, _)| (elements, size))
}

/// [`capture`], plus where the window's frame (its content and server-side
/// chrome, without the shadow or popups) lies in the capture (physical px).
pub fn capture_framed<R>(
    renderer: &mut R,
    window: &Window,
    scale: f64,
) -> Result<FramedWindowCapture<R>, String>
where
    R: Renderer + ImportAll + ImportMem + dispatcher::frame::SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    if !scale.is_finite() || scale <= 0.0 {
        return Err("window capture has no usable output scale".into());
    }
    let surface = window.wl_surface().ok_or("window has no surface")?;
    let view = with_states(surface.as_ref(), view_of).ok_or("window has no committed surface")?;
    let content = slot_size_of(window)
        .filter(|s| s.w > 0 && s.h > 0)
        .unwrap_or(window.geometry().size);
    if content.w <= 0 || content.h <= 0 {
        return Err("window capture has no usable size".into());
    }
    let ctx = XformCtx::new((0.0, 0.0), 1.0, (0.0, 0.0), scale);
    let slot = project_rect(ctx, 0.0, 0.0, content.w as f64, content.h as f64);
    let side = |v: f32| (v as f64 * scale).ceil() as i32;
    let (left, top, right, bottom) = decor::window::extents(window).map_or((0, 0, 0, 0), |e| {
        (side(e.left), side(e.top), side(e.right), side(e.bottom))
    });
    let mut bounds = Rectangle::new(
        (-left, -top).into(),
        (slot.size.w + left + right, slot.size.h + top + bottom).into(),
    );
    let frame = bounds;
    if decor::window::decorated(window)
        && let Some(theme) = decor::window::installed()
    {
        let shadow = theme.deco.metrics.shadow;
        let soft = (shadow.softness as f64 * scale).ceil() as i32;
        let offset = (shadow.offset_y as f64 * scale).round() as i32;
        bounds = bounds.merge(Rectangle::new(
            (bounds.loc.x - soft, bounds.loc.y + offset - soft).into(),
            (bounds.size.w + soft * 2, bounds.size.h + soft * 2).into(),
        ));
    }
    let fit = window_fit(
        (0, 0).into(),
        window.geometry(),
        view.dst,
        content,
        slot::resize_stretching(window, window.geometry().size),
    );
    for (popup, location) in PopupManager::popups_for_surface(surface.as_ref()) {
        let offset = crate::camera::transform::translate::fit::popup_offset(
            &fit,
            window.geometry(),
            location,
            popup.geometry().loc,
        );
        let bbox = bbox_from_surface_tree(popup.wl_surface(), (0, 0));
        let (sx, sy) = if matches!(&popup, PopupKind::InputMethod(_)) {
            (1.0, 1.0)
        } else {
            (fit.fit_sx, fit.fit_sy)
        };
        let x = (fit.fit_surf.0 + offset.x * fit.fit_sx + bbox.loc.x as f64 * sx) * scale;
        let y = (fit.fit_surf.1 + offset.y * fit.fit_sy + bbox.loc.y as f64 * sy) * scale;
        let end_x = x + bbox.size.w as f64 * sx * scale;
        let end_y = y + bbox.size.h as f64 * sy * scale;
        let popup_bounds = Rectangle::new(
            (x.floor() as i32, y.floor() as i32).into(),
            (
                (end_x.ceil() - x.floor()) as i32,
                (end_y.ceil() - y.floor()) as i32,
            )
                .into(),
        );
        bounds = bounds.merge(popup_bounds);
    }
    let size = bounds.size;
    if size.w <= 0 || size.h <= 0 {
        return Err("window capture has no usable physical size".into());
    }
    let ctx = XformCtx::new(
        (
            (bounds.loc.x as f64 + size.w as f64 / 2.0) / scale,
            (bounds.loc.y as f64 + size.h as f64 / 2.0) / scale,
        ),
        1.0,
        (size.w as f64, size.h as f64),
        scale,
    );
    let (elements, _) = window_elements(
        renderer,
        size,
        window,
        WindowPlacement {
            ctx,
            elem_loc: (0, 0).into(),
            slot_size: Some(content),
            crop_output: Rectangle::from_size(size),
        },
        Vec::new(),
        decor::render::Pass::Captured,
    );
    let (elements, _) = crop_elements(
        elements,
        window,
        ctx,
        (0, 0).into(),
        size,
        Rectangle::from_size(size),
    );
    Ok((
        elements,
        size,
        Rectangle::new(frame.loc - bounds.loc, frame.size),
    ))
}

pub fn visual_of(window: &Window) -> comp_model::request::VisualAttributes {
    let mut base = window
        .user_data()
        .get::<std::sync::Mutex<comp_model::request::VisualAttributes>>()
        .map(|v| *v.lock().unwrap())
        .unwrap_or_default();
    if base.scale.center {
        let size = window.geometry().size;
        base.scale.anchor = comp_model::request::LogicalOffset {
            x: f64::from(size.w) / 2.0,
            y: f64::from(size.h) / 2.0,
        };
    }
    crate::comp::animation::sample(window, base, crate::comp::animation::frame_time())
}

fn crop_elements<R>(
    elements: Vec<Element<R>>,
    window: &Window,
    ctx: XformCtx,
    loc: Point<i32, Logical>,
    size: Size<i32, Physical>,
    pane: Rectangle<i32, Physical>,
) -> (
    Vec<crate::window::draw::element::Element<R>>,
    Option<Rectangle<i32, Physical>>,
)
where
    R: Renderer + ImportAll + ImportMem + dispatcher::frame::SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    let visual = visual_of(window);
    let crop = visual.clip.map(|c| {
        if visual.transformed() {
            project_clip_unbounded(ctx, loc, c)
        } else {
            project_clip(ctx, loc, c, size)
        }
    });
    let elements: Vec<crate::window::draw::element::Untransformed<R>> =
        if !visual.visible || visual.scale.factor == 0.0 {
            Vec::new()
        } else if let Some(rect) = crop {
            elements
                .into_iter()
                .filter_map(|e| CropRenderElement::from_element(e, Scale::from(1.0), rect))
                .map(crate::window::draw::element::Untransformed::Cropped)
                .collect()
        } else {
            elements
                .into_iter()
                .map(crate::window::draw::element::Untransformed::Plain)
                .collect()
        };
    if !visual.transformed() {
        return (
            elements
                .into_iter()
                .map(crate::window::draw::element::Element::Plain)
                .collect(),
            crop,
        );
    }
    let factor = visual.scale.factor;
    let anchor = project_point(
        ctx,
        loc.x as f64 + visual.scale.anchor.x,
        loc.y as f64 + visual.scale.anchor.y,
    );
    let origin = project_point(ctx, 0.0, 0.0);
    let translated = project_point(ctx, visual.translate.x, visual.translate.y);
    let offset = Point::<i32, Physical>::from((
        ((1.0 - factor) * anchor.x as f64 + (translated.x as f64 - origin.x as f64)).round() as i32,
        ((1.0 - factor) * anchor.y as f64 + (translated.y as f64 - origin.y as f64)).round() as i32,
    ));
    let elements = elements
        .into_iter()
        .filter_map(|element| {
            crate::window::draw::element::Element::transformed(element, factor, offset, pane)
        })
        .collect();
    (elements, crop)
}

fn project_clip_unbounded(
    ctx: XformCtx,
    loc: Point<i32, Logical>,
    clip: comp_model::request::ClipRect,
) -> Rectangle<i32, Physical> {
    let x = loc.x as f64 + clip.x;
    let y = loc.y as f64 + clip.y;
    let a = project_point(ctx, x, y);
    let b = project_point(ctx, x + clip.width, y + clip.height);
    Rectangle::new(
        a,
        (
            b.x.saturating_sub(a.x).max(0),
            b.y.saturating_sub(a.y).max(0),
        )
            .into(),
    )
}

/// Bound projected corners to the framebuffer before subtracting them. Local
/// coordinates plus a moved window origin can span more than i32::MAX pixels.
fn project_clip(
    ctx: XformCtx,
    loc: Point<i32, Logical>,
    clip: comp_model::request::ClipRect,
    size: Size<i32, Physical>,
) -> Rectangle<i32, Physical> {
    let x = loc.x as f64 + clip.x;
    let y = loc.y as f64 + clip.y;
    let a = project_point(ctx, x, y);
    let b = project_point(ctx, x + clip.width, y + clip.height);
    let left = a.x.clamp(0, size.w.max(0));
    let top = a.y.clamp(0, size.h.max(0));
    let right = b.x.clamp(left, size.w.max(left));
    let bottom = b.y.clamp(top, size.h.max(top));
    Rectangle::new((left, top).into(), (right - left, bottom - top).into())
}

#[cfg(test)]
mod clip_tests {
    use super::*;
    #[test]
    fn pretransform_clip_keeps_pixels_that_translation_can_reveal() {
        let ctx = XformCtx::new((0.0, 0.0), 1.0, (100.0, 100.0), 1.0);
        let local = comp_model::request::ClipRect {
            x: 0.0,
            y: 0.0,
            width: 40.0,
            height: 40.0,
        };
        let projected = project_clip_unbounded(ctx, (-1000, 0).into(), local);
        assert!(projected.loc.x < 0);
        assert_eq!(projected.size, (40, 40).into());
        assert_eq!(
            project_clip(ctx, (-1000, 0).into(), local, (100, 100).into())
                .size
                .w,
            0
        );
    }

    #[test]
    fn clip_origin_and_zoom_cannot_overflow_physical_rectangles() {
        let size = Size::from((1280, 720));
        for zoom in [1.0, 1e20] {
            let ctx = XformCtx::new((0.0, 0.0), zoom, (1280.0, 720.0), 1.0);
            for origin in [i32::MIN, i32::MAX] {
                let r = project_clip(
                    ctx,
                    (origin, origin).into(),
                    comp_model::request::ClipRect {
                        x: i32::MAX as f64,
                        y: i32::MAX as f64,
                        width: i32::MAX as f64,
                        height: i32::MAX as f64,
                    },
                    size,
                );
                assert!(
                    r.loc
                        .x
                        .checked_add(r.size.w)
                        .is_some_and(|end| end <= size.w)
                );
                assert!(
                    r.loc
                        .y
                        .checked_add(r.size.h)
                        .is_some_and(|end| end <= size.h)
                );
            }
        }
    }
}
