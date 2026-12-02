// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The client corner clip (phase 2): a decorated window's content drawn through
//! a texture program that cuts it to the frame's rounded rectangle, so the
//! window is rounded all the way round, not only along the titlebar.
//!
//! One element type, [`Clipped`], wraps each of the toplevel's content
//! elements (and its subsurfaces; popups are not clipped). Its
//! draw sets the frame's default texture program to [`SHADER`] for the inner
//! element's own texture draw and restores it after: the clip is part of the
//! content's draw, so it costs no extra frame and no extra pass. The program is
//! reached through the renderer seam (`SceneDispatch::tex_program` /
//! `push_tex_program` / `pop_tex_program`); a renderer without one draws the
//! content unclipped (the square-bottom look), never nothing.
//!
//! The shader locates each fragment in OUTPUT PHYSICAL pixels through
//! `u_frag_to_phys`, which the GLES seam derives from the frame's own
//! projection and viewport, so the clip is right on every target the frame
//! draws into (the nested window's flipped surface, a KMS buffer, an offscreen
//! screencopy texture).

use smithay::backend::renderer::element::{
    Element, Id, Kind, RenderElement, UnderlyingStorage, WeakId,
};
use smithay::backend::renderer::gles::{Uniform, UniformName, UniformType};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Physical, Point, Rectangle, Scale, Transform};

use dispatcher::frame::{SceneDispatch, TexProgram};

/// The cache key the renderer seam compiles [`SHADER`] under.
pub const KEY: &str = "decor:rounded-clip";

/// The program's own uniforms (the seam adds `u_frag_to_phys`).
pub const UNIFORMS: &[(&str, UniformType)] = &[
    ("u_clip", UniformType::_4f),
    ("u_radius", UniformType::_1f),
    ("u_debug", UniformType::_1f),
];

/// The rounded-rect clip as a smithay custom texture shader (the default
/// texture shader, plus coverage of a rounded rectangle in output physical
/// pixels).
pub const SHADER: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

uniform mat3 u_frag_to_phys;
uniform vec4 u_clip;
uniform float u_radius;
// Diagnosis only (MIX_VIUD_CHROME_CLIP_DEBUG=1): the content is replaced by its
// own placement: red = p.x mod 256, green = p.y mod 256, blue = coverage.
uniform float u_debug;

float rounded_box(vec2 p, vec4 r, float radius) {
    vec2 half_size = r.zw * 0.5;
    vec2 q = p - r.xy - half_size;
    float rad = min(radius, min(half_size.x, half_size.y));
    vec2 d = abs(q) - half_size + vec2(rad);
    return length(max(d, 0.0)) + min(max(d.x, d.y), 0.0) - rad;
}

void main() {
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif

    vec2 p = (u_frag_to_phys * vec3(gl_FragCoord.xy, 1.0)).xy;
    float coverage = clamp(0.5 - rounded_box(p, u_clip, u_radius), 0.0, 1.0);
    // Premultiplied source and real translucency are both multiplied.
    color *= alpha;
    color *= coverage;
    if (u_debug > 0.5)
        color = vec4(fract(p.x / 256.0), fract(p.y / 256.0), coverage, 1.0);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    // The HDR composite decodes here (see `glsl::inject_decode`).
    gl_FragColor = VIU_OUT(color);
}
"#;

/// `MIX_VIUD_CHROME_CLIP_DEBUG=1`: draw the clipped content as its own placement
/// (see the shader), for diagnosing the clip on a live output. Read once.
pub fn debug() -> bool {
    use std::sync::OnceLock;
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| std::env::var_os("MIX_VIUD_CHROME_CLIP_DEBUG").is_some_and(|v| v == "1"))
}

/// The rounded rectangle content is cut to: the decorated window's whole
/// frame (output physical px) and its corner radius (physical px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    pub rect: Rectangle<i32, Physical>,
    pub radius: f32,
}

impl Clip {
    fn uniforms(&self) -> Vec<Uniform<'static>> {
        vec![
            Uniform::new(
                "u_clip",
                (
                    self.rect.loc.x as f32,
                    self.rect.loc.y as f32,
                    self.rect.size.w as f32,
                    self.rect.size.h as f32,
                ),
            ),
            Uniform::new("u_radius", self.radius),
            Uniform::new("u_debug", if debug() { 1.0f32 } else { 0.0 }),
        ]
    }

    /// The four corner squares the clip may cut, in physical px.
    fn corners(&self) -> [Rectangle<i32, Physical>; 4] {
        let r = self.radius.ceil() as i32;
        let (x0, y0) = (self.rect.loc.x, self.rect.loc.y);
        let (x1, y1) = (x0 + self.rect.size.w - r, y0 + self.rect.size.h - r);
        [(x0, y0), (x1, y0), (x0, y1), (x1, y1)]
            .map(|(x, y)| Rectangle::new((x, y).into(), (r, r).into()))
    }
}

/// The program, compiled once per renderer by the seam (`None` on a renderer
/// without texture programs: content then draws unclipped).
pub fn program<R: SceneDispatch>(renderer: &mut R) -> Option<TexProgram> {
    let names: Vec<UniformName<'static>> = UNIFORMS
        .iter()
        .map(|(name, kind)| UniformName::new(*name, *kind))
        .collect();
    renderer.tex_program(KEY, SHADER, &names)
}

/// A content element drawn through the rounded clip.
pub struct Clipped<E> {
    inner: E,
    id: std::sync::OnceLock<Id>,
    program: Option<TexProgram>,
    /// In the inner element's space: the corners `opaque_regions` cuts.
    clip: Clip,
    /// Where the shader cuts, in the space the frame is drawn in: `clip`,
    /// unless the element is drawn transformed (see [`Clipped::rescaled`]).
    drawn: Clip,
}

#[derive(Clone, Copy, PartialEq)]
struct Composition {
    clip: Clip,
    drawn: Clip,
    program: bool,
    alpha: f32,
}

#[derive(Clone, Copy)]
struct Commit {
    stamp: CommitCounter,
    buffer: CommitCounter,
    composition: Composition,
}

// Elements are rebuilt each frame. Retain a bounded translation history per
// weak element id, on the renderer thread, rather than feeding wrapper stamps
// into the client's unrelated damage counter. WeakId cannot test Wayland
// ObjectId liveness, so cap that cache too. Eviction means full damage, with a
// fresh global stamp that cannot alias a previous entry for the same surface.
#[derive(Default)]
struct Histories {
    next: CommitCounter,
    entries: std::collections::HashMap<WeakId, std::collections::VecDeque<Commit>>,
}
thread_local! {
    static COMMITS: std::cell::RefCell<Histories> = Default::default();
}

impl<E> Clipped<E> {
    /// Retain the shader and its already projected clip for an exit image.
    pub fn snapshot_clip(&self) -> (Option<TexProgram>, Clip) {
        (self.program.clone(), self.drawn)
    }
    /// Inspect the retained content when making a composition-only snapshot.
    pub fn inner_mut(&mut self) -> &mut E {
        &mut self.inner
    }
    pub fn new(inner: E, program: Option<TexProgram>, clip: Clip) -> Self {
        Clipped {
            inner,
            id: Default::default(),
            program,
            clip,
            drawn: clip,
        }
    }

    /// The same element drawn `scale` times as large about the origin and
    /// then moved by `offset` (a thumbnail). The shader's clip, which is in
    /// output physical px, follows the same transform, radius included. The
    /// opaque regions stay in the inner element's space, where the wrapping
    /// rescale and relocate map them.
    pub fn rescaled(mut self, scale: f64, offset: Point<i32, Physical>) -> Self {
        self.set_rescale(scale, offset);
        self
    }

    pub fn set_rescale(&mut self, scale: f64, offset: Point<i32, Physical>) {
        let r = self.clip.rect;
        let x0 = ((r.loc.x as f64 * scale).round() + offset.x as f64) as i32;
        let y0 = ((r.loc.y as f64 * scale).round() + offset.y as f64) as i32;
        let x1 = (((r.loc.x as f64 + r.size.w as f64) * scale).round() + offset.x as f64) as i32;
        let y1 = (((r.loc.y as f64 + r.size.h as f64) * scale).round() + offset.y as f64) as i32;
        self.drawn = Clip {
            rect: Rectangle::new(
                (x0, y0).into(),
                (x1.saturating_sub(x0).max(0), y1.saturating_sub(y0).max(0)).into(),
            ),
            radius: (self.clip.radius as f64 * scale) as f32,
        };
    }

    /// Compose a thumbnail transform with an existing composition transform.
    /// Keep the original clip for opaque-region reporting in inner space.
    pub fn append_rescale(&mut self, scale: f64, offset: Point<i32, Physical>) {
        let original = self.clip;
        self.clip = self.drawn;
        self.set_rescale(scale, offset);
        self.clip = original;
    }
}

impl<E: Element> Element for Clipped<E> {
    fn id(&self) -> &Id {
        // Enabling/disabling the clip changes damage-counter domains too.
        // A wrapper stamp must never compare equal to an unwrapped buffer's
        // counter and accidentally suppress the first square/rounded draw.
        self.id
            .get_or_init(|| self.inner.id().namespaced(0x6373_6463))
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit().stamp
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let current = self.commit();
        if commit == Some(current.stamp) {
            return DamageSet::default();
        }
        let previous = COMMITS.with_borrow(|histories| {
            histories
                .entries
                .get(&self.id().downgrade())?
                .iter()
                .find(|entry| Some(entry.stamp) == commit)
                .copied()
        });
        match previous {
            Some(previous) if previous.composition == current.composition => {
                self.inner.damage_since(scale, Some(previous.buffer))
            }
            _ => DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)]),
        }
    }

    /// The inner element's opaque region less the corners the clip cuts: what
    /// shows through a cut corner must still be drawn behind it.
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.program.is_none() || self.clip.radius <= 0.0 {
            return self.inner.opaque_regions(scale);
        }
        self.opaque_less_corners(scale)
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<E: Element> Clipped<E> {
    /// The client's identity for buffer ownership and exit capture. Rendering
    /// uses a separate identity because the wrapper owns its damage counter.
    pub fn source_id(&self) -> &Id {
        self.inner.id()
    }

    fn commit(&self) -> Commit {
        let buffer = self.inner.current_commit();
        let composition = Composition {
            clip: self.clip,
            drawn: self.drawn,
            program: self.program.is_some(),
            alpha: self.inner.alpha(),
        };
        COMMITS.with_borrow_mut(|histories| {
            let id = self.id().downgrade();
            if !histories.entries.contains_key(&id) {
                histories.entries.retain(|id, _| id.upgrade().is_some());
                if histories.entries.len() >= 1024 {
                    let oldest = histories
                        .entries
                        .iter()
                        .min_by_key(|(_, history)| history.back().map(|entry| entry.stamp))
                        .map(|(id, _)| id.clone())
                        .unwrap();
                    histories.entries.remove(&oldest);
                }
            }
            if let Some(last) = histories
                .entries
                .get(&id)
                .and_then(|history| history.back())
                && last.buffer == buffer
                && last.composition == composition
            {
                return *last;
            }
            histories.next.increment();
            let entry = Commit {
                stamp: histories.next,
                buffer,
                composition,
            };
            let history = histories.entries.entry(id).or_default();
            history.push_back(entry);
            if history.len() > 64 {
                history.pop_front();
            }
            entry
        })
    }
    /// The inner element's opaque region less the clip's corners, both in the
    /// inner element's space (never the drawn clip's, which a thumbnail has
    /// moved: the wrappers around this element map its regions themselves).
    fn opaque_less_corners(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let regions = self.inner.opaque_regions(scale);
        // Element-local, like the regions.
        let origin = self.inner.geometry(scale).loc;
        let corners = self
            .clip
            .corners()
            .map(|c| Rectangle::new(c.loc - origin, c.size));
        let kept = Rectangle::subtract_rects_many(regions.iter().copied(), corners);
        OpaqueRegions::from_slice(&kept)
    }
}

impl<R, E> RenderElement<R> for Clipped<E>
where
    R: Renderer + ImportAll + ImportMem + SceneDispatch,
    E: RenderElement<R>,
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
        if self.program.is_none() || self.drawn.radius <= 0.0 {
            return self
                .inner
                .draw(frame, src, dst, damage, opaque_regions, cache);
        }
        R::push_tex_program(frame, self.program.as_ref(), self.drawn.uniforms());
        let drawn = self
            .inner
            .draw(frame, src, dst, damage, opaque_regions, cache);
        R::pop_tex_program(frame);
        drawn
    }

    /// Never a plane: scanning the client buffer out directly would skip the
    /// clip.
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn translucent_clip_multiplies_coverage() {
        // Pin the actual shader statements, including their historical order.
        assert!(super::SHADER.contains("color *= alpha;\n    color *= coverage;"));
        assert!(!super::SHADER.contains("coverage / color.a"));
        let source = [0.2_f32, 0.3, 0.4, 0.5];
        let clipped = source.map(|channel| channel * 0.5);
        assert_eq!(clipped, [0.1, 0.15, 0.2, 0.25]);
    }

    use super::*;

    #[test]
    fn buffer_damage_stays_local_but_composition_damage_is_full() {
        struct Client {
            id: Id,
            buffer: CommitCounter,
            alpha: f32,
        }
        impl Element for Client {
            fn id(&self) -> &Id {
                &self.id
            }
            fn current_commit(&self) -> CommitCounter {
                self.buffer
            }
            fn src(&self) -> Rectangle<f64, Buffer> {
                Rectangle::from_size((200.0, 160.0).into())
            }
            fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
                Rectangle::new((100, 50).into(), (200, 160).into())
            }
            fn alpha(&self) -> f32 {
                self.alpha
            }
            fn damage_since(
                &self,
                _: Scale<f64>,
                commit: Option<CommitCounter>,
            ) -> DamageSet<i32, Physical> {
                if commit == Some(self.buffer) {
                    DamageSet::default()
                } else {
                    DamageSet::from_slice(&[Rectangle::new((20, 30).into(), (4, 5).into())])
                }
            }
        }
        let scale = Scale::from(1.0);
        let inner = Client {
            id: Id::new(),
            buffer: CommitCounter::default(),
            alpha: 1.0,
        };
        let rect = inner.geometry(scale);
        let mut clipped = Clipped::new(inner, None, Clip { rect, radius: 12.0 });
        assert_ne!(clipped.id(), clipped.inner.id());
        let before = clipped.current_commit();
        clipped.inner.buffer.increment();
        assert_eq!(
            clipped.damage_since(scale, Some(before)).as_ref(),
            &[Rectangle::new((20, 30).into(), (4, 5).into())]
        );
        let before = clipped.current_commit();
        clipped.set_rescale(0.5001, (0, 0).into());
        assert_eq!(
            clipped.damage_since(scale, Some(before)).as_ref(),
            &[Rectangle::from_size(rect.size)]
        );
        let before = clipped.current_commit();
        clipped.inner.alpha = 0.5;
        assert_eq!(
            clipped.damage_since(scale, Some(before)).as_ref(),
            &[Rectangle::from_size(rect.size)]
        );
    }

    #[test]
    fn clip_damage_changes_only_with_buffer_or_composition() {
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        let rect = Rectangle::new((100, 50).into(), (200, 160).into());
        let inner = SolidColorRenderElement::new(
            Id::new(),
            rect,
            CommitCounter::default(),
            [1.0; 4],
            Kind::Unspecified,
        );
        let clipped =
            Clipped::new(inner, None, Clip { rect, radius: 12.0 }).rescaled(0.5, (0, 0).into());
        let commit = clipped.current_commit();
        assert!(
            clipped
                .damage_since(Scale::from(1.0), Some(commit))
                .is_empty()
        );
        let drawn_rect = clipped.drawn.rect;
        let clipped = clipped.rescaled(0.5001, (0, 0).into());
        assert_eq!(clipped.drawn.rect, drawn_rect);
        assert_ne!(clipped.current_commit(), commit);
        let damage = clipped.damage_since(Scale::from(1.0), Some(commit));
        assert_eq!(damage.as_ref(), &[Rectangle::from_size(rect.size)]);
    }

    /// A thumbnail scales the element about the origin, then moves it: the
    /// clip rect and radius follow exactly (it is output-space uniforms).
    #[test]
    fn a_rescaled_clip_follows_the_element() {
        let clip = Clip {
            rect: Rectangle::new((100, 50).into(), (800, 600).into()),
            radius: 12.0,
        };
        let c = Clipped::new((), None, clip).rescaled(0.25, Point::from((1000, 700)));
        // Corners round once, half away from zero, as RescaleRenderElement's
        // geometry does: y 12.5 -> 13, bottom 162.5 -> 163.
        assert_eq!(
            c.drawn.rect,
            Rectangle::new((1025, 713).into(), (200, 150).into())
        );
        assert_eq!(c.drawn.radius, 3.0);
        // The opacity clip stays in the element's own space.
        assert_eq!(c.clip, clip);
        // Identity leaves it alone.
        let same = Clipped::new((), None, clip).rescaled(1.0, Point::from((0, 0)));
        assert_eq!(same.drawn, clip);
    }

    #[test]
    fn a_thumbnail_composes_with_the_window_transform() {
        let clip = Clip {
            rect: Rectangle::new((100, 80).into(), (200, 160).into()),
            radius: 12.0,
        };
        let mut element = Clipped::new((), None, clip).rescaled(0.5, (50, 40).into());
        element.append_rescale(0.25, (10, 20).into());
        assert_eq!(
            element.drawn.rect,
            Rectangle::new((35, 40).into(), (25, 20).into())
        );
        assert_eq!(element.drawn.radius, 1.5);
        assert_eq!(element.clip, clip);
    }

    #[test]
    fn extreme_composed_clip_coordinates_saturate() {
        let clip = Clip {
            rect: Rectangle::new((i32::MAX - 4, i32::MIN + 4).into(), (100, 100).into()),
            radius: 12.0,
        };
        let element = Clipped::new((), None, clip).rescaled(64.0, (i32::MAX, i32::MIN).into());
        assert_eq!(element.drawn.rect.loc, (i32::MAX, i32::MIN).into());
        assert!(element.drawn.rect.size.w >= 0 && element.drawn.rect.size.h >= 0);
    }

    /// A fully opaque element at a fixed place.
    struct Opaque {
        id: Id,
        geometry: Rectangle<i32, Physical>,
    }

    impl Element for Opaque {
        fn id(&self) -> &Id {
            &self.id
        }
        fn current_commit(&self) -> CommitCounter {
            CommitCounter::default()
        }
        fn src(&self) -> Rectangle<f64, Buffer> {
            Rectangle::from_size((1.0, 1.0).into())
        }
        fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
            self.geometry
        }
        fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
            OpaqueRegions::from_slice(&[Rectangle::from_size(self.geometry.size)])
        }
    }

    /// A thumbnail moves only the shader's clip: the corners cut from the
    /// opaque region stay in the element's own (local) space, where the
    /// rescale and relocate wrappers map them.
    #[test]
    fn a_rescaled_clip_cuts_the_same_opaque_corners() {
        let geometry = Rectangle::new((100, 50).into(), (800, 600).into());
        let clip = Clip {
            rect: geometry,
            radius: 12.0,
        };
        let scale = Scale::from(1.0);
        let plain = Clipped::new(
            Opaque {
                id: Id::new(),
                geometry,
            },
            None,
            clip,
        );
        let before = plain.opaque_less_corners(scale);
        let moved = plain.rescaled(0.25, Point::from((1000, 700)));
        let after = moved.opaque_less_corners(scale);
        assert_eq!(
            before.iter().collect::<Vec<_>>(),
            after.iter().collect::<Vec<_>>()
        );
        let covers = |p: Point<i32, Physical>| after.iter().any(|r| r.contains(p));
        // Local corners are cut; the middle and the edges between them stay.
        assert!(!covers((0, 0).into()));
        assert!(!covers((799, 599).into()));
        assert!(covers((400, 300).into()));
        assert!(covers((12, 0).into()));
        assert!(covers((0, 12).into()));
    }

    #[test]
    fn the_shader_keeps_smithays_defines_marker() {
        assert!(SHADER.lines().any(|l| l.trim() == "//_DEFINES_"));
        assert!(
            !SHADER.contains("#version 3"),
            "smithay compiles texture shaders as GLSL ES 1.00"
        );
    }

    #[test]
    fn the_corner_squares_sit_in_the_corners() {
        let clip = Clip {
            rect: Rectangle::new((10, 20).into(), (100, 50).into()),
            radius: 7.5,
        };
        let [tl, tr, bl, br] = clip.corners();
        assert_eq!(tl, Rectangle::new((10, 20).into(), (8, 8).into()));
        assert_eq!(tr.loc, (102, 20).into());
        assert_eq!(bl.loc, (10, 62).into());
        assert_eq!(br.loc, (102, 62).into());
    }
}
