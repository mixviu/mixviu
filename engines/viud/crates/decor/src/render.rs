// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A window's chrome as scene elements: the rasterised titlebar band, the
//! border strips below it, and the 9-slice shadow behind everything.
//!
//! Each window keeps its chrome in its user data ([`elements`] builds it on
//! first use): the state, the last images, and stable element ids. The images
//! are re-rasterised only when the state, the theme generation or the scale
//! changes; otherwise the same textures and commits come back, so the damage
//! tracker sees nothing new. That is the whole idle story: no timer, no tick.

use std::cell::RefCell;
use std::rc::Rc;

use crate::layout::{CaptionButton, ChromeLayout, DecoExtents};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ImportMem, Renderer};
use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::raster;
use crate::state::{Chrome, ChromeState};
use crate::theme::ChromeTheme;

/// A rasterised chrome texture (or a slice of one) placed at a fixed physical
/// rectangle. The geometry is the chrome's own decision, whatever scale the
/// damage tracker asks with; the commit moves when the image is redrawn.
pub struct Piece<R: Renderer> {
    id: Id,
    commit: CommitCounter,
    inner: MemoryRenderBufferRenderElement<R>,
    src: Rectangle<f64, Buffer>,
    dst: Rectangle<i32, Physical>,
}

impl<R: Renderer> Piece<R> {
    pub fn texture(&self) -> &R::TextureId {
        self.inner.texture()
    }
}

impl<R: Renderer> Element for Piece<R> {
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.dst
    }

    fn damage_since(
        &self,
        _scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.commit) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.dst.size)])
        }
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // The buffer is already in physical pixels. A crop of a fully
        // opaque texture covers exactly the clipped destination. Never
        // stretch a partial region across a nine-slice shadow or outline.
        let unit = Scale::from(1.0);
        let full = Rectangle::from_size(self.inner.geometry(unit).size);
        if self.alpha() == 1.0 && self.inner.opaque_regions(unit).contains(&full) {
            OpaqueRegions::from_slice(&[Rectangle::from_size(self.dst.size)])
        } else {
            OpaqueRegions::default()
        }
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R> RenderElement<R> for Piece<R>
where
    R: Renderer + ImportMem,
    R::TextureId: 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.inner
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

smithay::render_elements! {
    /// One element of a window's chrome.
    pub ChromeElement<R> where R: ImportMem;
    Piece = Piece<R>,
    Solid = SolidColorRenderElement,
}

/// A window's chrome elements: `front` sits above the window's content (the
/// titlebar and the border strips, which never overlap it), `back` below
/// everything of the window (the shadow).
pub struct Elements<R: ImportMem> {
    pub front: Vec<ChromeElement<R>>,
    pub back: Vec<ChromeElement<R>>,
    /// The rounded rectangle the window's content is cut to
    /// ([`crate::clip::Clipped`]); `None` when nothing is cut (maximised).
    pub clip: Option<crate::clip::Clip>,
}

impl<R: ImportMem> Default for Elements<R> {
    fn default() -> Self {
        Elements {
            front: Vec::new(),
            back: Vec::new(),
            clip: None,
        }
    }
}

/// What the last raster was made from; a different key re-rasterises.
#[derive(Clone, PartialEq)]
struct RasterKey {
    commit: u64,
    scale_bits: u32,
}

/// Which drawing of a window the chrome is for. Each keeps its own element
/// ids, commit counters and rasters, so a window drawn in place and captured
/// (a hover thumbnail) in the same frame never makes either look changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    /// The window where it is on screen. Pointer hover state lives here.
    Presented,
    /// A capture at its own origin and scale (screenshots, thumbnails).
    Captured,
}

/// The captured pass's chrome: a distinct type in the window's user data.
/// Captures at two scales at once (a screenshot taken while a tip previews
/// the same window) re-raster it each time; that corner is accepted, as
/// both are brief.
#[derive(Default)]
struct CapturedChrome(RefCell<WindowChrome>);

/// Free `window`'s captured-pass rasters (titlebar, shadow, corners) when no
/// capture needs them any more, e.g. when the last hover thumbnail of it
/// hides. The user-data entry stays (it cannot be removed), empty.
pub fn release_captured(window: &Window) {
    if let Some(captured) = window.user_data().get::<CapturedChrome>() {
        *captured.0.borrow_mut() = WindowChrome::default();
    }
}

/// The per-window chrome, kept in the window's user data.
#[derive(Default)]
struct WindowChrome {
    chrome: Chrome,
    layout: Option<(LayoutKey, Rc<ChromeLayout>)>,
    titlebar: Option<(RasterKey, MemoryRenderBuffer, Size<i32, Buffer>)>,
    shadow: Option<(ShadowKey, MemoryRenderBuffer, u32)>,
    commit: CommitCounter,
    shadow_commit: CommitCounter,
    titlebar_id: Option<Id>,
    shadow_ids: Option<[Id; 9]>,
    border_ids: Option<[Id; 5]>,
    /// The clip last logged.
    last_clip: Option<crate::clip::Clip>,
    /// The border's two bottom corners (an arc each), when the frame is rounded.
    corners: Option<(CornerKey, MemoryRenderBuffer, i32)>,
    outline: Option<(CornerKey, MemoryRenderBuffer, i32)>,
    outline_ids: Option<[Id; 9]>,
}

#[derive(Clone, Copy, PartialEq)]
struct LayoutKey {
    revision: u64,
    size: (i32, i32),
    theme: u64,
    hidden: bool,
}

impl WindowChrome {
    fn layout_key(&self, size: (i32, i32), generation: u64, hidden: bool) -> LayoutKey {
        LayoutKey {
            revision: self.chrome.layout_revision(),
            size,
            theme: generation,
            hidden,
        }
    }

    fn layout(
        &mut self,
        theme: &crate::layout::DecoTheme,
        generation: u64,
        hidden: bool,
    ) -> Rc<ChromeLayout> {
        let key = self.layout_key(self.chrome.state().content_size, generation, hidden);
        if let Some((cached, layout)) = &self.layout
            && *cached == key
        {
            return Rc::clone(layout);
        }
        let mut layout = self.chrome.state().layout(theme);
        if hidden {
            layout.hide_title_bar(theme.metrics.border_thickness);
        }
        let layout = Rc::new(layout);
        self.layout = Some((key, Rc::clone(&layout)));
        layout
    }
}

#[derive(Clone, PartialEq)]
struct CornerKey {
    radius_bits: u32,
    thickness: i32,
    colour_bits: [u32; 4],
}

#[derive(Clone, PartialEq)]
struct ShadowKey {
    radius_bits: u32,
    softness_bits: u32,
    alpha_bits: u32,
}

/// The title an xdg toplevel set, or an X11 window's `_NET_WM_NAME`/`WM_NAME`.
pub(crate) fn title_of(window: &Window) -> String {
    if let Some(x11) = window.x11_surface() {
        return x11.title();
    }
    window
        .toplevel()
        .and_then(|toplevel| {
            smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().ok().and_then(|role| role.title.clone()))
            })
        })
        .unwrap_or_default()
}

fn toplevel_has(window: &Window, state: xdg_toplevel::State) -> bool {
    window.toplevel().is_some_and(|toplevel| {
        toplevel.with_committed_state(|s| s.is_some_and(|s| s.states.contains(state)))
    })
}

/// Update `window`'s chrome state from what the window itself says (focus =
/// the `activated` state the client was configured with, the title,
/// maximised) and the slot's logical size; keeps hover and press. Returns the
/// state now in force.
fn refresh(
    chrome: &mut Chrome,
    window: &Window,
    content_size: Size<i32, smithay::utils::Logical>,
) -> ChromeState {
    let mut next = chrome.state().clone();
    if let Some(x11) = window.x11_surface() {
        // The X11 counterparts: `_NET_WM_STATE_FOCUSED` / `_MAXIMIZED_*` as the
        // WM last set them.
        next.focused = x11.is_activated();
    } else {
        next.focused = toplevel_has(window, xdg_toplevel::State::Activated);
    }
    next.maximized = crate::window::constrained(window);
    next.title = title_of(window);
    next.menu_side = crate::window::menu_side(window);
    if let Some(theme) = crate::window::installed() {
        next.band = theme.band;
        next.captions = theme.captions;
        next.action_style = Some(theme.action_style);
        next.action_stroke = theme.action_stroke;
    }
    next.actions = crate::window::actions(window);
    next.content_size = (content_size.w, content_size.h);
    chrome.update(next, crate::window::generation());
    chrome.state().clone()
}

/// Set which caption button the pointer is over and which is held, for
/// `window` (the input seam calls this). Returns whether the chrome changed,
/// i.e. whether a frame is owed.
pub fn set_pointer(
    window: &Window,
    hovered: Option<CaptionButton>,
    cluster_hovered: bool,
    pressed: Option<CaptionButton>,
) -> bool {
    let cell = window
        .user_data()
        .get_or_insert(|| RefCell::new(WindowChrome::default()));
    let mut wc = cell.borrow_mut();
    let state = wc.chrome.state();
    if state.hovered == hovered
        && state.cluster_hovered == cluster_hovered
        && state.pressed == pressed
    {
        return false;
    }
    let mut next = wc.chrome.state().clone();
    next.hovered = hovered;
    next.cluster_hovered = cluster_hovered;
    next.pressed = pressed;
    wc.chrome.update(next, crate::window::generation())
}

/// The chrome's layout for `window` at its current state, in its frame space
/// (logical px, the frame's top-left at 0,0), for hit-testing.
pub fn layout_of(window: &Window) -> Option<Rc<ChromeLayout>> {
    if !crate::window::decorated(window) {
        return None;
    }
    let cell = window
        .user_data()
        .get_or_insert(|| RefCell::new(WindowChrome::default()));
    let wc = cell.borrow();
    let size = wc.chrome.state().content_size;
    let size = if size.0 > 1 && size.1 > 1 {
        crate::state::content_vec(size)
    } else {
        let size = window.geometry().size;
        crate::layout::vec2(size.w.max(1) as f32, size.h.max(1) as f32)
    };
    drop(wc);
    layout_for(window, size)
}

pub fn layout_for(window: &Window, size: crate::layout::Vec2) -> Option<Rc<ChromeLayout>> {
    let theme = crate::window::installed()?;
    let cell = window
        .user_data()
        .get_or_insert(|| RefCell::new(WindowChrome::default()));
    let mut wc = cell.borrow_mut();
    let size = (size.x as i32, size.y as i32);
    let generation = crate::window::generation();
    let hidden = crate::title_bar::hidden(window);
    let key = wc.layout_key(size, generation, hidden);
    if let Some((cached, layout)) = &wc.layout
        && *cached == key
    {
        return Some(Rc::clone(layout));
    }
    refresh(&mut wc.chrome, window, Size::from(size));
    Some(wc.layout(&theme.deco, generation, hidden))
}

pub fn action_tip(
    window: &Window,
    revision: u64,
    index: usize,
) -> Option<(crate::layout::Rect, String)> {
    let layout = layout_of(window)?;
    let cell = window.user_data().get::<RefCell<WindowChrome>>()?;
    let wc = cell.borrow();
    let actions = &wc.chrome.state().actions;
    if actions.revision != revision {
        return None;
    }
    let item = actions.items.get(index)?;
    let rect = layout.action_buttons.iter().find(|(i, _)| *i == index)?.1;
    Some((rect, item.tooltip.clone()))
}

// Check the uploaded alpha once per raster change, including the corners.
fn opaque_titlebar(argb: &[u8]) -> bool {
    !argb.is_empty() && argb.chunks_exact(4).all(|pixel| pixel[3] == 255)
}

fn ensure_ids<const N: usize>(slot: &mut Option<[Id; N]>) -> [Id; N] {
    slot.get_or_insert_with(|| std::array::from_fn(|_| Id::new()))
        .clone()
}
fn piece<R>(
    renderer: &mut R,
    id: Id,
    commit: CommitCounter,
    buffer: &MemoryRenderBuffer,
    src: Rectangle<f64, Buffer>,
    dst: Rectangle<i32, Physical>,
    clip: Rectangle<i32, Physical>,
    opacity: f32,
) -> Option<ChromeElement<R>>
where
    R: Renderer + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    if dst.size.w <= 0 || dst.size.h <= 0 {
        return None;
    }
    // Clip to the pane: crop the destination and take the matching part of
    // the source, so nothing bleeds into a neighbouring pane.
    let clipped = dst.intersection(clip)?;
    let (sx, sy) = (
        src.size.w / dst.size.w as f64,
        src.size.h / dst.size.h as f64,
    );
    let src = Rectangle::new(
        (
            src.loc.x + (clipped.loc.x - dst.loc.x) as f64 * sx,
            src.loc.y + (clipped.loc.y - dst.loc.y) as f64 * sy,
        )
            .into(),
        (clipped.size.w as f64 * sx, clipped.size.h as f64 * sy).into(),
    );
    let inner = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        clipped.loc.to_f64(),
        buffer,
        Some(opacity),
        None,
        None,
        Kind::Unspecified,
    )
    .ok()?;
    Some(ChromeElement::Piece(Piece {
        id,
        commit,
        inner,
        src,
        dst: clipped,
    }))
}

/// `window`'s chrome around its content at `content` (physical px: the slot as
/// drawn), at `scale` physical px per logical px (output scale × zoom),
/// clipped to `clip` (the pane being drawn), for `pass`. Empty when the window
/// gets no chrome ([`crate::window::decorated`]).
pub fn elements<R>(
    renderer: &mut R,
    window: &Window,
    content: Rectangle<i32, Physical>,
    content_size: Size<i32, smithay::utils::Logical>,
    scale: f64,
    clip: Rectangle<i32, Physical>,
    pass: Pass,
    opacity: f32,
) -> Elements<R>
where
    R: Renderer + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let mut out = Elements::default();
    let Some(theme) = crate::window::installed() else {
        return out;
    };
    if toplevel_has(window, xdg_toplevel::State::Fullscreen)
        || window
            .x11_surface()
            .is_some_and(|x| x.is_fullscreen() || x.is_override_redirect())
        || scale <= 0.0
    {
        return out;
    }
    let ChromeTheme { deco, .. } = &*theme;
    let data = window.user_data();
    let cell = match pass {
        Pass::Presented => data.get_or_insert(|| RefCell::new(WindowChrome::default())),
        Pass::Captured => &data.get_or_insert(CapturedChrome::default).0,
    };
    let mut wc = cell.borrow_mut();
    let state = refresh(&mut wc.chrome, window, content_size);
    let ssd = crate::window::decorated(window);
    let hidden = ssd && crate::title_bar::hidden(window);
    let mut layout = (*wc.layout(deco, crate::window::generation(), hidden)).clone();
    let s = scale as f32;
    let extents = if ssd {
        crate::window::frame_extents(window, deco)
    } else {
        DecoExtents::default()
    };
    if !ssd {
        layout.window = crate::layout::rect(0.0, 0.0, content_size.w as f32, content_size.h as f32);
    }

    // The frame's physical origin: the content's corner less the extents.
    let pixels = |logical: f32| (logical * s).round() as i32;
    let origin = content.loc - Point::from((pixels(extents.left), pixels(extents.top)));

    // CSD retains its own titlebar and input geometry.
    if ssd && !hidden {
        // Titlebar band.
        let key = RasterKey {
            commit: wc.chrome.commit(),
            scale_bits: s.to_bits(),
        };
        if wc.titlebar.as_ref().is_none_or(|(k, ..)| *k != key) {
            let slot_w = layout.title_slot.w * s;
            let mask = crate::text::title_mask(
                &state.title,
                &deco.metrics.title_font_family,
                deco.metrics.fitted_title_size(s),
                deco.metrics.title_font_weight.0,
                slot_w,
                s,
            );
            let image = raster::titlebar(deco, &layout, &state, s, mask.as_ref());
            let size = Size::<i32, Buffer>::from((image.width as i32, image.height as i32));
            let pixels = image.to_argb8888();
            let buffer = MemoryRenderBuffer::from_slice(
                &pixels,
                Fourcc::Argb8888,
                size,
                1,
                Transform::Normal,
                opaque_titlebar(&pixels).then(|| vec![Rectangle::from_size(size)]),
            );
            wc.titlebar = Some((key, buffer, size));
            wc.commit.increment();
        }
        let titlebar_id = wc.titlebar_id.get_or_insert_with(Id::new).clone();
        if let Some((_, buffer, size)) = &wc.titlebar {
            let dst = Rectangle::new(origin, (size.w, size.h).into());
            if let Some(e) = piece(
                renderer,
                titlebar_id,
                wc.commit,
                buffer,
                Rectangle::from_size(size.to_f64()),
                dst,
                clip,
                opacity,
            ) {
                out.front.push(e);
            }
        }
    }
    // The frame, rounded all the way round unless maximised: the content is cut
    // to it (phase 2, `clip::Clipped`), the titlebar band rounds its top.
    let radius = if state.maximized || (!ssd && !theme.clip_floating) {
        0.0
    } else {
        deco.metrics.corner_radius * s
    };
    // Round each inset from the same physical content rect. Rounding the
    // whole frame independently can move its far edges when the bar toggles.
    let extra_width = (layout.window.w - layout.content.w - extents.left - extents.right).max(0.0);
    let frame_w = content.size.w + pixels(extents.left) + pixels(extents.right + extra_width);
    let frame_h = content.size.h + pixels(extents.top) + pixels(extents.bottom);
    let frame_rect = Rectangle::<i32, Physical>::new(origin, (frame_w, frame_h).into());
    if radius > 0.0 {
        out.clip = Some(crate::clip::Clip {
            rect: frame_rect,
            radius,
        });
    }
    // Logged when it changes (map, move, resize, maximise), not per frame:
    // what the content is cut to, for diagnosis.
    if wc.last_clip != out.clip {
        info!(
            "chrome clip {:?}: {:?} (content {:?}, scale {s})",
            title_of(window),
            out.clip,
            content
        );
        wc.last_clip = out.clip;
    }

    // A compositor-owned outline for SSD and CSD alike. It sits inside the
    // visible frame, never changes client geometry or intercepts input, and
    // shares the content clip's radius. Nine small slices stay cached at idle.
    {
        // Activation is a client protocol hint, not keyboard-focus authority.
        // The primary seat maintains this root-surface marker synchronously,
        // including popup grabs and Xwayland, independently of client ACKs.
        let focused = protocols::window::ident::surface(window)
            .is_some_and(|surface| protocols::window::ident::keyboard_focused(&surface));
        let border = if focused {
            theme.palette.outline_focused
        } else {
            theme.palette.outline_unfocused
        };
        let b = s;
        // A client supplying its own rounded alpha still gets a rounded
        // compositor outline; disabling the content clip must not square it.
        let radius = if state.maximized {
            0.0
        } else {
            deco.metrics.corner_radius * s
        };
        let radius = radius.min(frame_w as f32 / 2.0).min(frame_h as f32 / 2.0);
        let rr = radius.ceil().max(b.ceil()) as i32;
        let colour = [border.r, border.g, border.b, border.a];
        let key = CornerKey {
            radius_bits: radius.to_bits(),
            thickness: b.to_bits() as i32,
            colour_bits: colour.map(f32::to_bits),
        };
        if wc.outline.as_ref().is_none_or(|(k, ..)| *k != key) {
            let dim = (rr * 2 + 1) as u32;
            let mut tile = raster::Image::new(dim, dim);
            for y in 0..dim {
                for x in 0..dim {
                    let d = design::frame::rounded_box(
                        (x as f32 + 0.5, y as f32 + 0.5),
                        (0.0, 0.0),
                        (dim as f32, dim as f32),
                        radius,
                        radius,
                    );
                    let a = design::frame::coverage(d) - design::frame::coverage(d + b);
                    tile.pixels[(y * dim + x) as usize] =
                        [border.r * a, border.g * a, border.b * a, a];
                }
            }
            let buffer = MemoryRenderBuffer::from_slice(
                &tile.to_argb8888(),
                Fourcc::Argb8888,
                (dim as i32, dim as i32),
                1,
                Transform::Normal,
                None,
            );
            wc.outline = Some((key, buffer, rr));
            wc.commit.increment();
        }
        let ids = ensure_ids(&mut wc.outline_ids);
        if let Some((_, buffer, rr)) = &wc.outline {
            let c = *rr;
            let cols = [
                (0, c, 0.0, c as f64),
                (c, frame_w - c, c as f64, 1.0),
                (frame_w - c, frame_w, c as f64 + 1.0, c as f64),
            ];
            let rows = [
                (0, c, 0.0, c as f64),
                (c, frame_h - c, c as f64, 1.0),
                (frame_h - c, frame_h, c as f64 + 1.0, c as f64),
            ];
            for (j, &(ya, yb, sy, sh)) in rows.iter().enumerate() {
                for (i, &(xa, xb, sx, sw)) in cols.iter().enumerate() {
                    if i == 1 && j == 1 {
                        continue;
                    }
                    if let Some(e) = piece(
                        renderer,
                        ids[j * 3 + i].clone(),
                        wc.commit,
                        buffer,
                        Rectangle::new((sx, sy).into(), (sw, sh).into()),
                        Rectangle::new(
                            (origin.x + xa, origin.y + ya).into(),
                            (xb - xa, yb - ya).into(),
                        ),
                        clip,
                        opacity,
                    ) {
                        out.front.push(e);
                    }
                }
            }
        }
    }

    // Shadow: a 9-slice of one cached tile around the frame, dropped by the
    // offset, behind everything of the window.
    let shadow = deco.metrics.shadow;
    let alpha = deco.shadow_alpha(state.focus());
    if alpha > 0.0 && shadow.softness > 0.0 {
        let radius = if state.maximized {
            0.0
        } else {
            deco.metrics.corner_radius * s
        };
        let softness = shadow.softness * s;
        let skey = ShadowKey {
            radius_bits: radius.to_bits(),
            softness_bits: softness.to_bits(),
            alpha_bits: alpha.to_bits(),
        };
        if wc.shadow.as_ref().is_none_or(|(k, ..)| *k != skey) {
            let tile = raster::shadow_tile(shadow.color, alpha, radius, softness);
            let size = (tile.image.width as i32, tile.image.height as i32);
            let buffer = MemoryRenderBuffer::from_slice(
                &tile.image.to_argb8888(),
                Fourcc::Argb8888,
                size,
                1,
                Transform::Normal,
                None,
            );
            wc.shadow = Some((skey, buffer, tile.corner));
            wc.shadow_commit.increment();
        }
        let ids = ensure_ids(&mut wc.shadow_ids);
        if let Some((_, buffer, corner)) = &wc.shadow {
            let c = *corner as i32;
            let soft = softness.round() as i32;
            let frame = Rectangle::<i32, Physical>::new(
                (origin.x, origin.y + (shadow.offset_y * s).round() as i32).into(),
                frame_rect.size,
            );
            // The shadow box is the frame grown by the softness.
            let (x0, y0) = (frame.loc.x - soft, frame.loc.y - soft);
            let (x3, y3) = (
                frame.loc.x + frame.size.w + soft,
                frame.loc.y + frame.size.h + soft,
            );
            let (x1, y1, x2, y2) = (x0 + c, y0 + c, (x3 - c).max(x0 + c), (y3 - c).max(y0 + c));
            let cols = [
                (x0, x1, 0.0, c as f64),
                (x1, x2, c as f64, 1.0),
                (x2, x3, c as f64 + 1.0, c as f64),
            ];
            let rows = [
                (y0, y1, 0.0, c as f64),
                (y1, y2, c as f64, 1.0),
                (y2, y3, c as f64 + 1.0, c as f64),
            ];
            let mut i = 0;
            for &(ya, yb, sy, sh) in &rows {
                for &(xa, xb, sx, sw) in &cols {
                    let dst = Rectangle::new((xa, ya).into(), (xb - xa, yb - ya).into());
                    let src = Rectangle::new((sx, sy).into(), (sw, sh).into());
                    if let Some(e) = piece(
                        renderer,
                        ids[i].clone(),
                        wc.shadow_commit,
                        buffer,
                        src,
                        dst,
                        clip,
                        opacity,
                    ) {
                        out.back.push(e);
                    }
                    i += 1;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn a_single_translucent_pixel_disqualifies_the_band() {
        let mut band = raster::Image::new(3, 2);
        band.pixels.fill([0.0, 0.0, 0.0, 1.0]);
        assert!(opaque_titlebar(&band.to_argb8888()));
        for alpha in [0.0, 0.99] {
            band.pixels[5][3] = alpha;
            assert!(!opaque_titlebar(&band.to_argb8888()));
        }
    }

    #[test]
    fn layout_cache_survives_hover_and_invalidates_for_geometry() {
        let theme = crate::layout::presets::mac(crate::layout::Mode::Light);
        let mut chrome = WindowChrome::default();
        let state = ChromeState {
            title: "Demo".into(),
            content_size: (640, 480),
            ..Default::default()
        };
        chrome.chrome.update(state.clone(), 1);
        let first = chrome.layout(&theme, 1, false);
        assert!(Rc::ptr_eq(&first, &chrome.layout(&theme, 1, false)));
        let mut hovered = state.clone();
        hovered.hovered = Some(CaptionButton::Close);
        chrome.chrome.update(hovered, 1);
        assert!(Rc::ptr_eq(&first, &chrome.layout(&theme, 1, false)));
        let mut resized = state;
        resized.content_size.0 = 800;
        chrome.chrome.update(resized, 1);
        let second = chrome.layout(&theme, 1, false);
        assert!(!Rc::ptr_eq(&first, &second));
        let mut renamed = chrome.chrome.state().clone();
        renamed.title = "Renamed".into();
        chrome.chrome.update(renamed, 1);
        let third = chrome.layout(&theme, 1, false);
        assert!(!Rc::ptr_eq(&second, &third));
        let mut actions = chrome.chrome.state().clone();
        actions.actions.revision = 1;
        chrome.chrome.update(actions, 1);
        let fourth = chrome.layout(&theme, 1, false);
        assert!(!Rc::ptr_eq(&third, &fourth));
        assert!(!Rc::ptr_eq(&fourth, &chrome.layout(&theme, 2, false)));
    }
}
