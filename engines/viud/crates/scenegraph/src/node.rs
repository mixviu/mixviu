// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `DrawNode` — the owned, renderer-agnostic draw currency. Scene contributors
//! (and, increasingly, systems' `draw()`) describe WHAT to draw and at WHICH
//! `Layer`; the single `lower()` seam turns a node into the renderer's
//! `SceneElement` at the backend boundary (importing dmabuf into a native
//! texture on renderers that prefer it, passthrough on GLES). This replaces the
//! old implicit push-order assembly: layering is now explicit and the
//! node→element lowering lives in exactly one place.

use crate::scene::element::{PreImported, SceneElement};
use dispatcher::frame::SceneDispatch;
use slots::world::frame::base::Layer;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::{ImportAll, ImportDma, ImportMem, Renderer, Texture};
use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Physical, Point, Rectangle, Scale};

type UI = ui_surface::UiRenderElement;
pub enum CoverageOwner {
    Window(Window),
    CulledWindow(Window, Rectangle<i32, Physical>),
    Background(WlSurface),
}

type CoverageObserver<'a, R> = dyn FnMut(CoverageOwner, &[SceneElement<R>]) + 'a;

/// One unit of drawable content, generic over the active renderer `R`.
/// A renderer-agnostic wl_surface tree to draw: systems/contributors carry the
/// surface + placement, and the backend builds the `WaylandSurfaceRenderElement`s
/// at `lower()` time (one tree → many elements for subsurfaces). This is the
/// goal-(B) shape — no `<R>`, no smithay render element constructed by the
/// contributor.
pub struct SurfaceNode {
    pub surface: WlSurface,
    pub location: Point<i32, Physical>,
    pub scale: f64,
    pub alpha: f32,
}

pub enum DrawNode<R: Renderer> {
    /// Renderer-agnostic surface tree (lowered to layershell elements).
    Surface(SurfaceNode),
    Pointer(world::seat::pointer::element::PointerRenderElement<R>),
    Layershell(WaylandSurfaceRenderElement<R>),
    /// One window's surfaces and decorations, kept together through lowering.
    Window {
        window: Window,
        elements: Vec<world::window::draw::element::Element<R>>,
    },
    CulledWindow {
        window: Window,
        reach: Rectangle<i32, Physical>,
    },
    /// Canvas content such as the cursor or a listed capture element.
    Canvas {
        elem: world::canvas::draw::element::Element<R>,
    },
    /// UI UI surface (world or screen); imported via dmabuf on native renderers.
    UI(UI),
    /// World UI surface clipped to a viewport pane's physical rect.
    UiCropped {
        elem: UI,
        crop: smithay::utils::Rectangle<i32, Physical>,
    },
    /// An effects-host element (`EffectHost::produce`), imported from its dmabuf
    /// into the composing renderer at `lower()`. Renderer-neutral: the node is
    /// not typed on any effects renderer.
    Effect(effects::EffectElement),
    /// A texture already imported into `R`.
    Texture(PreImported<R>),
    Solid(SolidColorRenderElement),
    /// A CPU-rasterised image (the region-select hint), screen space.
    Memory(smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement<R>),
    /// A live window thumbnail, screen space (`world::window::draw::thumbnail`).
    Thumbnail(world::window::draw::thumbnail::Thumb<R>),
    Ghost(world::window::draw::ghost::Ghost<R>),
}

/// A layered collection of draw nodes. Contributors push at explicit `Layer`
/// bands (BACKGROUND..POINTER); `lower()` orders them topmost-first and turns
/// them into the renderer's `SceneElement` list.
pub struct Plan<R: Renderer> {
    nodes: Vec<(Layer, DrawNode<R>)>,
}

impl<R: Renderer> Default for Plan<R> {
    fn default() -> Self {
        Self { nodes: Vec::new() }
    }
}

impl<R> Plan<R>
where
    R: Renderer + ImportAll + ImportDma + ImportMem + SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, layer: Layer, node: DrawNode<R>) {
        self.nodes.push((layer, node));
    }

    pub fn extend<I: IntoIterator<Item = DrawNode<R>>>(&mut self, layer: Layer, nodes: I) {
        for node in nodes {
            self.nodes.push((layer, node));
        }
    }

    /// Order topmost-first (higher Layer drawn on top → emitted first, matching
    /// smithay's first-is-front element order) and lower each node. Nodes whose
    /// dmabuf import fails are dropped for this frame. Returns the elements plus a
    /// lockstep [`ElementMeta`] per element: its space (`World` for client
    /// windows + UI-world panels, so the renderer can restrict AA to world
    /// content) and whether it's a client `window` (only those feed the shader
    /// pipeline's window-rects/window-textures set).
    pub fn lower(
        self,
        renderer: &mut R,
    ) -> (Vec<SceneElement<R>>, Vec<dispatcher::frame::ElementMeta>) {
        self.lower_observing_coverage(renderer, None)
    }

    /// Visit each window and background tree in render order, with the
    /// elements belonging to that owner.
    pub fn lower_observing_coverage(
        mut self,
        renderer: &mut R,
        mut observe: Option<&mut CoverageObserver<'_, R>>,
    ) -> (Vec<SceneElement<R>>, Vec<dispatcher::frame::ElementMeta>) {
        use dispatcher::frame::ElementMeta;
        self.nodes.sort_by_key(|n| std::cmp::Reverse(n.0));
        let mut elements = Vec::new();
        let mut meta = Vec::new();
        for (band, node) in self.nodes {
            if let DrawNode::CulledWindow { window, reach } = node {
                if band > slots::world::frame::base::LAYER_BACKGROUND
                    && let Some(observe) = observe.as_mut()
                {
                    observe(CoverageOwner::CulledWindow(window, reach), &[]);
                }
                continue;
            }
            // World content is exactly windows + UI-world panels; everything
            // else (bevy, parallax, screen UI, layershell, pointer, solids) is
            // screen-space. Client windows are tagged WINDOW (a subset of world):
            // only they feed the shader pipeline's window-rects/window-textures
            // set. UI-world panels/placeholders stay WORLD — AA-eligible, but
            // kept out of the window-set so glass/window-glow never treat a
            // placeholder as a window.
            let m = match &node {
                DrawNode::Canvas { .. } | DrawNode::Window { .. } => ElementMeta::WINDOW,
                DrawNode::UiCropped { .. } => ElementMeta::WORLD,
                _ => ElementMeta::SCREEN,
            };
            let start = elements.len();
            let owner = observe.as_ref().and_then(|_| match &node {
                DrawNode::Window { window, .. }
                    if band > slots::world::frame::base::LAYER_BACKGROUND =>
                {
                    Some(CoverageOwner::Window(window.clone()))
                }
                DrawNode::Surface(node) if band == slots::world::frame::base::LAYER_BACKGROUND => {
                    Some(CoverageOwner::Background(node.surface.clone()))
                }
                _ => None,
            });
            elements.extend(node.lower(renderer));
            meta.resize(elements.len(), m);
            if let (Some(owner), Some(observe)) = (owner, observe.as_mut()) {
                observe(owner, &elements[start..]);
            }
        }
        (elements, meta)
    }
}

impl<R> DrawNode<R>
where
    R: Renderer + ImportAll + ImportDma + ImportMem + SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    pub fn lower(self, renderer: &mut R) -> Vec<SceneElement<R>> {
        match self {
            DrawNode::CulledWindow { .. } => Vec::new(),
            DrawNode::Window { elements, .. } => elements
                .into_iter()
                .map(|element| {
                    SceneElement::Canvas(world::canvas::draw::element::Element::Window(element))
                })
                .collect(),
            DrawNode::Surface(n) => {
                render_elements_from_surface_tree::<R, WaylandSurfaceRenderElement<R>>(
                    renderer,
                    &n.surface,
                    n.location,
                    Scale::from(n.scale),
                    n.alpha,
                    Kind::Unspecified,
                )
                .into_iter()
                .map(SceneElement::Layershell)
                .collect()
            }
            DrawNode::Pointer(e) => vec![SceneElement::Pointer(e)],
            DrawNode::Layershell(e) => vec![SceneElement::Layershell(e)],
            DrawNode::Canvas { elem, .. } => vec![SceneElement::Canvas(elem)],
            DrawNode::Texture(e) => vec![SceneElement::Texture(e)],
            DrawNode::Solid(e) => vec![SceneElement::Sentinel(e)],
            DrawNode::Memory(e) => vec![SceneElement::Memory(e)],
            DrawNode::Thumbnail(e) => vec![SceneElement::Thumbnail(e)],
            DrawNode::Ghost(e) => vec![SceneElement::Ghost(e)],
            // An UI element is always a GL texture on the renderer's own
            // context (wgpu-GL); there is no dmabuf behind it.
            DrawNode::UI(e) => vec![SceneElement::Surface(e)],
            DrawNode::UiCropped { elem, crop } => {
                use smithay::backend::renderer::element::utils::CropRenderElement;
                // Geometry is physical and scale-independent, so the crop scale is
                // irrelevant.
                CropRenderElement::from_element(elem, Scale::from(1.0), crop)
                    .map(SceneElement::SurfaceCropped)
                    .into_iter()
                    .collect()
            }
            DrawNode::Effect(e) => {
                import_texture(renderer, &e.dmabuf, e.location, e.size, 1.0, e.id, e.commit)
                    .into_iter()
                    .collect()
            }
        }
    }
}

/// Import a dmabuf into a native `PreImported` texture (drops the node on failure).
#[allow(clippy::too_many_arguments)]
fn import_texture<R>(
    renderer: &mut R,
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
    location: smithay::utils::Point<i32, smithay::utils::Physical>,
    size: smithay::utils::Size<i32, smithay::utils::Physical>,
    world_zoom: f64,
    id: smithay::backend::renderer::element::Id,
    commit: smithay::backend::renderer::utils::CommitCounter,
) -> Option<SceneElement<R>>
where
    R: Renderer + ImportAll + ImportDma + ImportMem + SceneDispatch,
    R::TextureId: Texture + Clone + Send + 'static,
{
    match renderer.import_dmabuf(dmabuf, None) {
        Ok(texture) => Some(SceneElement::Texture(PreImported {
            texture,
            location,
            size,
            world_zoom,
            id,
            commit,
        })),
        Err(err) => {
            error!("draw.node: dmabuf import into the active renderer failed: {err}");
            None
        }
    }
}
