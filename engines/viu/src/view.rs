// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! One scene drawn with egui: the ten families laid out as flexbox with taffy
//! ([`flex`], Quoin's own layout engine) and painted and hit-tested at those
//! rectangles ([`paint`]).
//!
//! The UI is runtime-side state only: what it shows arrives as a
//! [`SceneMessage::Replace`] per accepted revision, and every interaction
//! leaves as a message the host's handler turns into a Bus event. Its look is
//! the session's (`crate::appearance::Look`), installed on the egui context
//! whenever it changes; before the first one arrives a scene uses the
//! embedded design (an edge page in dark mode, as Quoin's panel token is).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use decor::Srgba;
use design::LinearRgba;
use egui::Color32;
use scene::{Node, ResolvedScene};
use serde_json::{Value, json};
use toolkit::theme::Theme;

use crate::appearance::Look;
use crate::templates::children;
pub use viu::flex::list_height;
use viu::flex::{self, text};
pub(crate) use viu::flex::{flag, number};

mod paint;
pub(crate) mod readback;
pub(crate) mod tip;
#[cfg(test)]
pub(crate) mod work;

pub(crate) use flex::SceneLayout;
pub use tip::{Tip, TipAt};

/// Text size where a node names none (Quoin's 13 px).
pub const TEXT_SIZE: f32 = 13.0;
/// The layout key of the frame's close button.
pub const CLOSE_ID: &str = "chrome:close";

/// Read-only projection of the real panel resolver for the Mix gallery.
pub fn panel_palette(scheme: &str, mode: &str) -> Result<Value, String> {
    panel_palette_preview(
        scheme,
        mode,
        design::scale::DEFAULT_STRENGTH,
        design::Contrast::Normal,
    )
}

pub fn panel_palette_preview(
    scheme: &str,
    mode: &str,
    strength: f64,
    contrast: design::Contrast,
) -> Result<Value, String> {
    if !design::scale::STRENGTHS.contains(&strength) {
        return Err("unknown tint strength".into());
    }
    let theme = Theme::for_context(design::DesignContext {
        scheme: design::Scheme::from_name(scheme).ok_or("unknown scheme")?,
        mode: design::Mode::from_name(mode).ok_or("unknown mode")?,
        contrast,
        ..Default::default()
    });
    let roles = paint::roles(&theme, strength)?;
    let hex = |c: design::LinearRgba| {
        let [r, g, b, a] = c.to_srgba8();
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    };
    let mut colours = serde_json::Map::new();
    for name in [
        "background",
        "raised",
        "hover",
        "pressed",
        "foreground",
        "muted",
        "faint",
        "border",
        "accent",
        "accent-fill",
        "accent-soft",
        "link",
        "focus",
        "danger",
        "warning",
        "success",
        "selected",
        "selected-hover",
        "selected-foreground",
        "selected-border",
        "selected-hover-border",
    ] {
        colours.insert(
            name.into(),
            json!(hex(roles.panel(name).ok_or("missing role")?)),
        );
    }
    let accent = design::roles::from_bytes(theme.accent().ok_or("missing accent")?.to_srgba8());
    let before = design::roles::shipped_panel(theme.dictionary(), theme.mode(), accent);
    let mut changes = Vec::new();
    for name in [
        "border",
        "foreground",
        "muted",
        "accent",
        "link",
        "selected",
        "selected-hover",
        "selected-foreground",
        "selected-border",
    ] {
        let old = before[name];
        let new = roles.panel(name).ok_or("missing change role")?;
        changes.push(json!({"role":name,"before":hex(old),"after":hex(new),"changed":old.to_srgba8()!=new.to_srgba8()}));
    }
    for name in ["danger", "warning", "success"] {
        let old = before[name];
        let new = roles.panel(name).ok_or("missing status role")?;
        changes.push(json!({"role":name,"before":hex(old),"after":hex(new),"changed":old.to_srgba8()!=new.to_srgba8()}));
    }
    colours.insert("changes".into(), json!(changes));
    colours.insert("status-fallbacks".into(), json!(roles.status_fallbacks));
    colours.insert("neutral".into(), json!(roles.scale.neutral.map(hex)));
    colours.insert("accent-ramp".into(), json!(roles.scale.accent.map(hex)));
    colours.insert("relation".into(), json!(roles.selection.relation));
    colours.insert("fallback".into(), json!(roles.selection.fallback));
    colours.insert(
        "steps".into(),
        json!([
            roles.selection.fill.step,
            roles.selection.hover.step,
            roles.selection.ink.step,
            roles.selection.border.step
        ]),
    );
    Ok(Value::Object(colours))
}

/// What one surface draws: an accepted revision and its prepared rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Content {
    pub tree: ResolvedScene,
    pub lists: crate::templates::PreparedLists,
    pub revision: u64,
    /// The dialog frame, when the scene is a dialog with `chrome:true`.
    pub frame: Option<Frame>,
    /// The scene sits in the dialog seat (framed or not): Escape hides it.
    pub dialog: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub title: String,
}

/// Where an interaction goes: the citizen, the handler per kind, and the
/// payload's identity. A node inside a list row carries the LIST's route and
/// the row item, as Quoin's rows do.
#[derive(Debug)]
pub struct Route {
    pub scene: String,
    pub citizen: String,
    pub node: String,
    pub item: Option<Value>,
    pub ancestors: Option<Value>,
    pub click: Option<String>,
    pub context: Option<String>,
    pub change: Option<String>,
    pub submit: Option<String>,
}

impl Route {
    pub(crate) fn new(tree: &ResolvedScene, id: &str, node: &Node) -> Route {
        let port = |name: &str| {
            node.ports
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Route {
            scene: tree.name.clone(),
            citizen: tree.citizen.clone(),
            node: id.to_owned(),
            item: None,
            ancestors: None,
            click: port("on_click"),
            context: port("on_context"),
            change: port("on_change"),
            submit: port("on_submit"),
        }
    }

    /// The handler for `kind` and the event body `{scene,node,kind,value?,item?}`.
    pub fn event(&self, kind: &str, value: Option<Value>) -> Option<(&str, &str, Value)> {
        let handler = match kind {
            "click" => self.click.as_deref(),
            "context" => self.context.as_deref(),
            "change" => self.change.as_deref(),
            _ => self.submit.as_deref(),
        }?;
        let mut body = json!({"scene": self.scene, "node": self.node, "kind": kind});
        if let Some(value) = value {
            body["value"] = value;
        }
        if let Some(item) = &self.item {
            body["item"] = item.clone();
        }
        if let Some(path) = &self.ancestors {
            body["ancestors"] = path.clone();
        }
        Some((&self.citizen, handler, body))
    }
}

#[derive(Clone, Debug)]
pub enum SceneMessage {
    /// A new revision to draw.
    Replace(Arc<Content>),
    /// Restyle with the session's look, keeping local edits and focus.
    Appearance(Arc<Look>),
    Click(Arc<Route>),
    Event(String, String, Value),
    /// A secondary (right) click on a node with `on_context`.
    Context(Arc<Route>),
    Menu(Arc<Route>, egui::Pos2, Vec<toolkit::menu::Entry>),
    Toggle(Arc<Route>, String, bool),
    Input(Arc<Route>, String, String),
    Submit(Arc<Route>, String),
    /// The dialog frame's close button (or Escape in a dialog).
    Close,
    EscapeEdge,
    EdgeFocus(bool),
    /// Show (`Some`) or hide (`None`) this scene's hover tip.
    Tooltip(Option<TipAt>),
    /// The host took this scene's tip down (a menu opened): forget it, so
    /// the next hover shows it again.
    ForgetTip,
}

pub(crate) fn colour(c: Srgba) -> Color32 {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(byte(c.r), byte(c.g), byte(c.b), byte(c.a))
}

pub(crate) fn linear(c: LinearRgba) -> Color32 {
    egui::Rgba::from_rgba_unmultiplied(c.red as f32, c.green as f32, c.blue as f32, c.alpha as f32)
        .into()
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, as Quoin parses scene colours.
pub fn hex(value: &str) -> Option<Color32> {
    let digits = value.strip_prefix('#')?;
    if !digits.is_ascii() {
        return None;
    }
    let nibble = |i: usize| {
        u8::from_str_radix(&digits[i..i + 1], 16)
            .ok()
            .map(|v| v * 17)
    };
    let byte = |i: usize| u8::from_str_radix(digits.get(i..i + 2)?, 16).ok();
    let (r, g, b, a) = match digits.len() {
        3 => (nibble(0)?, nibble(1)?, nibble(2)?, 255),
        4 => (nibble(0)?, nibble(1)?, nibble(2)?, nibble(3)?),
        6 => (byte(0)?, byte(2)?, byte(4)?, 255),
        8 => (byte(0)?, byte(2)?, byte(4)?, byte(6)?),
        _ => return None,
    };
    Some(Color32::from_rgba_unmultiplied(r, g, b, a))
}

/// `#rrggbbaa`, the form [`hex`] reads back (sRGB, unmultiplied).
pub fn hex_of(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
}

/// Optional host metadata: `window: { ..., "autofocus": "search" }` opts an
/// edge into a keyboard request after a press or key reveal finishes.
/// Hover reveals never request keyboard focus.
pub fn autofocus(tree: &ResolvedScene) -> Option<&str> {
    let id = tree.window.as_ref()?.get("autofocus")?.as_str()?;
    fn visible(tree: &ResolvedScene, id: &str, target: &str, depth: usize) -> bool {
        if depth > tree.nodes.len() {
            return false;
        }
        let Some(node) = tree.nodes.get(id) else {
            return false;
        };
        !flag(node, "hidden")
            && ((id == target && node.family == "field")
                || children(node).any(|child| visible(tree, child, target, depth + 1)))
    }
    visible(tree, "root", id, 0).then_some(id)
}

/// The egui id of a document field, for focus.
pub fn field_id(id: &str) -> egui::Id {
    egui::Id::unique(("scene-field", id))
}

/// The embedded design a scene draws with before the session look arrives:
/// an edge page in dark mode (Quoin's panel token), a dialog as the design
/// selects.
fn embedded(dialog: bool) -> Arc<Theme> {
    use std::sync::OnceLock;
    static EDGE: OnceLock<Arc<Theme>> = OnceLock::new();
    static DIALOG: OnceLock<Arc<Theme>> = OnceLock::new();
    if dialog {
        DIALOG.get_or_init(|| Arc::new(Theme::embedded())).clone()
    } else {
        EDGE.get_or_init(|| {
            Arc::new(Theme::for_context(design::DesignContext {
                mode: design::Mode::Dark,
                ..design::DesignContext::default()
            }))
        })
        .clone()
    }
}

// Hold both identities. A binding or visibility edit through Arc::make_mut
// detaches from this content even when the revision number stays the same.
// refresh expires both slots on look or image visibility changes, setup on
// font installation. Scroll and motion only transform the result in paint.
// Every host install of chrome, design metrics or fonts must go through
// setup. The context identity alone cannot detect a style change.
struct CachedLayout {
    content: Arc<Content>,
    atlas: Arc<egui::Galley>,
    context: egui::Context,
    viewport: egui::ViewportId,
    pixels_per_point: f32,
    bounds: egui::Rect,
    layout: Arc<SceneLayout>,
}

/// Paint can move hit rectangles. Detach on the first write so each pass
/// starts from the solver's original coordinates.
#[derive(Clone, Default)]
struct PresentedLayout(Arc<SceneLayout>);

impl std::ops::Deref for PresentedLayout {
    type Target = SceneLayout;

    fn deref(&self) -> &SceneLayout {
        &self.0
    }
}

impl std::ops::DerefMut for PresentedLayout {
    fn deref_mut(&mut self) -> &mut SceneLayout {
        Arc::make_mut(&mut self.0)
    }
}

/// Resolved once per session look. The panel aliases and the page use
/// different accent policies, so keep both sets of colours.
#[derive(Debug)]
pub(crate) struct PanelStyle {
    theme: Arc<Theme>,
    pub(crate) palette: decor::Palette,
    pub(crate) style: design::ResolvedStyle,
    pub(crate) scroll: egui::style::ScrollStyle,
    roles: Option<design::roles::Roles>,
}

impl PanelStyle {
    pub(crate) fn new(theme: Arc<Theme>) -> Self {
        let style = theme.style();
        Self {
            palette: crate::appearance::page(&theme, false),
            roles: paint::roles(&theme, design::scale::DEFAULT_STRENGTH).ok(),
            scroll: toolkit::style::scroll_style(&style),
            style,
            theme,
        }
    }
}

/// One scene surface's program.
pub struct SceneUi {
    #[cfg(test)]
    pub(crate) attempts: usize,
    #[cfg(test)]
    resolutions: usize,
    motion: toolkit::scene_motion::SceneMotion,
    content: Arc<Content>,
    authored: Arc<Content>,
    lengths: Option<viu::lengths::Lengths>,
    panel: Arc<PanelStyle>,
    text: text::Text,
    look: Option<Arc<Look>>,
    fallback_theme: Option<Arc<Theme>>,
    /// Local text of the fields being edited, by instance key, until the
    /// scene's own `value` port changes.
    edits: BTreeMap<String, String>,
    /// Local toggle states, likewise.
    toggles: BTreeMap<String, bool>,
    images: crate::images::Prepared,
    missing_images: BTreeMap<crate::images::ImageKey, (f64, crate::images::RowStamp)>,
    image_view: (std::sync::Weak<SceneLayout>, BTreeMap<String, f32>),
    /// Uploaded icons by (asset, pixel width, pixel height, logical size bits).
    /// Catalogue sizes use the shared bounded half-point buckets.
    textures: BTreeMap<(u64, u32, u32, u32), egui::TextureHandle>,
    /// The latest pass's layout, as drawn.
    layout: PresentedLayout,
    // Overlay height probes and painted passes can alternate at different
    // bounds. Keep one fit result for each.
    responsive_layouts: RefCell<[Option<CachedLayout>; 2]>,
    /// The pass in which the look was last installed. egui starts using new
    /// fonts with the pass after it, so sizes measured in this one are not kept.
    fonts_pass: Option<u64>,
    /// Each scrolling list's offset (points from its top).
    scroll: BTreeMap<String, f32>,
    /// The look installed on the context: (look identity, dialog).
    installed: Option<(Option<Arc<Look>>, bool)>,
    /// The surface's keyboard focus as last seen (edges report changes).
    focused: Option<bool>,
    /// The hover tip's state between passes.
    hover: tip::Hover,
}

impl SceneUi {
    pub fn new(content: Arc<Content>) -> SceneUi {
        Self::with_session(content, None)
    }

    #[cfg(test)]
    pub(crate) fn with_look(content: Arc<Content>, look: Arc<Look>) -> SceneUi {
        Self::with_session(content, Some(look))
    }

    pub(crate) fn with_session(content: Arc<Content>, look: Option<Arc<Look>>) -> SceneUi {
        Self::start(content, look, None)
    }

    pub(crate) fn with_theme(content: Arc<Content>, theme: Arc<Theme>) -> SceneUi {
        Self::start(content, None, Some(theme))
    }

    fn start(
        authored: Arc<Content>,
        look: Option<Arc<Look>>,
        fallback_theme: Option<Arc<Theme>>,
    ) -> SceneUi {
        let mut ui = SceneUi {
            #[cfg(test)]
            attempts: 0,
            #[cfg(test)]
            resolutions: 0,
            motion: toolkit::scene_motion::SceneMotion::default(),
            hover: tip::Hover::default(),
            images: Default::default(),
            missing_images: Default::default(),
            image_view: Default::default(),
            content: authored.clone(),
            lengths: None,
            text: text::Text::default(),
            panel: look.as_ref().map_or_else(
                || {
                    let theme = fallback_theme
                        .clone()
                        .unwrap_or_else(|| embedded(authored.dialog));
                    Arc::new(PanelStyle::new(theme))
                },
                |look| look.panel().clone(),
            ),
            authored,
            look: None,
            fallback_theme,
            edits: BTreeMap::new(),
            toggles: BTreeMap::new(),
            textures: BTreeMap::new(),
            layout: PresentedLayout::default(),
            responsive_layouts: RefCell::default(),
            fonts_pass: None,
            scroll: BTreeMap::new(),
            installed: None,
            focused: None,
        };
        ui.refresh(Some(ui.authored.clone()), look);
        ui
    }

    pub(crate) fn theme(&self) -> Arc<Theme> {
        self.panel.theme.clone()
    }

    fn text_scale(&self) -> f32 {
        self.look.as_ref().map_or(1.0, |look| look.text_scale)
    }

    /// The scene palette: the look's, or the embedded design's.
    pub(crate) fn palette(&self) -> decor::Palette {
        self.panel.palette
    }

    /// The opaque page: the secondary pair's surface for an edge, the base
    /// pair's for a dialog. `shell.scene.layout` reports it as `page`.
    pub fn page(&self) -> Color32 {
        colour(self.palette().base.surface)
    }

    pub(crate) fn apply_appearance(&mut self, look: Arc<Look>) {
        self.refresh(None, Some(look));
    }

    fn set_images(&mut self, images: crate::images::Prepared) {
        // Only document fallbacks participate in layout. A refresh drops
        // lazily resolved row pictures without changing their dimensions.
        if self
            .images
            .keys()
            .filter(|k| k.0.is_empty())
            .ne(images.keys())
        {
            self.responsive_layouts = RefCell::default();
        }
        self.images = images;
        self.missing_images.clear();
    }

    /// Stage content and appearance together. A refused revision must not
    /// change the next restyle's source, local edits, scroll or live images.
    pub(crate) fn refresh(
        &mut self,
        next: Option<Arc<Content>>,
        appearance: Option<Arc<Look>>,
    ) -> bool {
        let authored = next.as_ref().unwrap_or(&self.authored);
        let look = appearance.as_ref().or(self.look.as_ref());
        let look_changed = !crate::appearance::same_look(look, self.look.as_ref());
        let theme = look
            .map(|look| look.theme.clone())
            .or_else(|| self.fallback_theme.clone())
            .unwrap_or_else(|| embedded(authored.dialog));
        let panel = if Arc::ptr_eq(&theme, &self.panel.theme) {
            self.panel.clone()
        } else if let Some(look) = look {
            look.panel().clone()
        } else {
            Arc::new(PanelStyle::new(theme.clone()))
        };
        let mut style = look.map_or_else(|| panel.style, |look| look.length_style);
        let scale = look.map_or(1.0, |look| look.text_scale);
        // Text steps scale in TextStyle::node_size. Their line boxes are
        // separate lengths shared by the toast and the fitted Notes row.
        let line_scale = f64::from(scale) * f64::from(theme.interface_size_scale());
        style.notification_line_height *= line_scale;
        style.notification_summary_height *= line_scale;
        let images = |tree: &ResolvedScene, _: &crate::templates::PreparedLists| {
            crate::images::prepare(tree, None, toolkit::icons::stroke_width(&theme))
        };
        let lengths = viu::lengths::Lengths::new(&style);
        if next.is_some() || scale != self.text_scale() || self.lengths.as_ref() != Some(&lengths) {
            #[cfg(test)]
            {
                self.attempts += 1;
            }
            let mut tree = authored.tree.clone();
            let prepared = match viu::preparation::prepare(
                &mut tree,
                viu::preparation::Rows::Checked(&authored.lists),
                &lengths,
                viu::preparation::TextScale::Panel(scale),
                images,
            ) {
                Ok(prepared) => prepared,
                Err(error) => {
                    tracing::error!(?error, "scene length validation failed");
                    return false;
                }
            };
            let draft = Content {
                tree,
                lists: prepared.lists,
                revision: authored.revision,
                frame: authored.frame.clone(),
                dialog: authored.dialog,
            };
            #[cfg(test)]
            {
                self.resolutions += 1;
            }
            self.set_images(prepared.images);
            self.lengths = Some(lengths);
            if let Some(next) = next {
                self.forget_overridden(&next);
                self.authored = next;
            }
            if self.content.as_ref() != &draft {
                self.content = Arc::new(draft);
                self.responsive_layouts = RefCell::default();
                self.text = text::Text::default();
            }
        } else {
            self.set_images(images(&self.content.tree, &self.content.lists));
        }
        self.panel = panel;
        if look_changed {
            self.text = text::Text::default();
            self.responsive_layouts = RefCell::default();
        }
        if let Some(look) = appearance {
            self.look = Some(look);
        }
        let live: std::collections::BTreeSet<_> = self
            .images
            .values()
            .map(|asset| match asset {
                crate::images::Asset::Svg(svg) => svg.id,
                crate::images::Asset::Raster(raster) => raster.id,
            })
            .collect();
        self.textures.retain(|(id, ..), _| live.contains(id));
        true
    }

    /// The resolved body and mono roles used by scene layout and paint.
    pub(crate) fn text_styles(&self) -> flex::TextStyles {
        let theme = self.theme();
        let scale = self.text_scale();
        let body_size = self
            .look
            .as_ref()
            .map_or(self.panel.style.body_size, |look| {
                look.length_style.body_size
            });
        let role = |role| {
            let scale = scale
                * if role == design::TypographyRole::Mono {
                    1.0
                } else {
                    theme.interface_size_scale()
                };
            let record = design::active_typography(Some(theme.typography()), role);
            flex::TextStyle {
                size: if role == design::TypographyRole::Ui {
                    body_size as f32
                } else if record.font_size > 0.0 {
                    record.font_size as f32 * scale
                } else {
                    TEXT_SIZE * scale
                },
                line_height: record.line_height.map(|h| h as f32 * scale),
                scale,
            }
        };
        flex::TextStyles {
            ui: role(design::TypographyRole::Ui),
            mono: role(design::TypographyRole::Mono),
        }
    }

    /// The revision this UI last applied (`applied_revision`).
    pub fn revision(&self) -> u64 {
        self.content.revision
    }

    pub(crate) fn content(&self) -> &Arc<Content> {
        &self.content
    }

    #[cfg(test)]
    pub(crate) fn resolved_tree(&self) -> &ResolvedScene {
        &self.content.tree
    }

    /// The latest pass's layout (scroll offsets not applied).
    #[cfg(test)]
    pub(crate) fn layout(&self) -> &SceneLayout {
        &self.layout
    }

    /// How far list `list` is scrolled.
    #[cfg(test)]
    pub(crate) fn scrolled(&self, list: &str) -> f32 {
        self.scroll.get(list).copied().unwrap_or(0.0)
    }

    /// Focus document field `id` if the current layout draws it; the next
    /// pass applies it. Whether the field was there.
    pub fn focus_field(&self, ctx: &egui::Context, id: &str) -> bool {
        let drawn = self.layout.nodes.contains_key(id)
            && self.content.tree.nodes.get(id).is_some_and(|node| {
                node.family == "field" && node.ports.get("enabled") != Some(&Value::Bool(false))
            });
        if drawn {
            ctx.memory_mut(|memory| memory.request_focus(field_id(id)));
        }
        drawn
    }

    /// Which local state a new revision overrides: a field or toggle whose
    /// authored `value` changed, every list row instance, and the place of a
    /// scrolling area whose `scroll_key` changed.
    fn forget_overridden(&mut self, next: &Content) {
        let previous = &self.content.tree;
        let differs = |id: &str, port: &str| {
            next.tree.nodes.get(id).and_then(|n| n.ports.get(port))
                != previous.nodes.get(id).and_then(|n| n.ports.get(port))
        };
        let changed = |id: &str| differs(id, "value");
        let node_of = |key: &str| key.rsplit('/').next().unwrap_or_default().to_owned();
        let row_changed = |key: &str| key.contains('#');
        self.edits
            .retain(|key, _| !row_changed(key) && !changed(&node_of(key)));
        self.toggles
            .retain(|key, _| !row_changed(key) && !changed(&node_of(key)));
        self.scroll.retain(|id, _| !differs(id, "scroll_key"));
    }
}

impl SceneUi {
    pub fn setup(&mut self, ctx: &egui::Context) {
        // Before the first pass: egui binds new fonts from the next pass on,
        // and the first pass already measures text in the named families.
        crate::appearance::install_with_palette(
            ctx,
            &self.theme(),
            self.text_scale(),
            self.palette(),
        );
        self.responsive_layouts = RefCell::default();
        self.fonts_pass = Some(ctx.cumulative_pass_nr());
        self.installed = Some((self.look.clone(), self.content.dialog));
    }

    pub fn show(&mut self, ui: &mut egui::Ui, emit: &mut Vec<SceneMessage>) {
        self.show_with_readback(ui, emit, None);
    }

    pub(crate) fn show_with_readback(
        &mut self,
        ui: &mut egui::Ui,
        emit: &mut Vec<SceneMessage>,
        readback: Option<&mut readback::Readback>,
    ) {
        let ctx = ui.ctx().clone();
        if !self.installed.as_ref().is_some_and(|(look, dialog)| {
            *dialog == self.content.dialog
                && crate::appearance::same_look(look.as_ref(), self.look.as_ref())
        }) {
            self.setup(&ctx);
        }
        // Escape: a dialog hides (Quoin's chrome::dialog), an edge reports it.
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            emit.push(if self.content.dialog {
                SceneMessage::Close
            } else {
                SceneMessage::EscapeEdge
            });
        }
        if !crate::mount::is_overlay(&self.content.tree) {
            let focused = ctx.input(|input| input.focused);
            if self.focused.is_some_and(|was| was != focused) {
                emit.push(SceneMessage::EdgeFocus(focused));
            }
            self.focused = Some(focused);
        }
        self.layout = PresentedLayout(self.layout_at(&ctx, ui.max_rect()));
        paint::paint(self, ui, emit, readback);
    }

    pub(crate) fn fit_layout(&self, ctx: &egui::Context, width: f32) -> Arc<SceneLayout> {
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, f32::INFINITY));
        self.layout_at(ctx, bounds)
    }

    fn layout_at(&self, ctx: &egui::Context, bounds: egui::Rect) -> Arc<SceneLayout> {
        let installing = self.fonts_pass == Some(ctx.cumulative_pass_nr());
        let atlas = self.text.begin(ctx, installing);
        let mut cache = self.responsive_layouts.borrow_mut();
        let slot = &mut cache[usize::from(bounds.height().is_finite())];
        let pixels_per_point = ctx.pixels_per_point();
        let viewport = ctx.viewport_id();
        if !installing
            && let Some(cached) = slot
            && Arc::ptr_eq(&cached.content, &self.content)
            && Arc::ptr_eq(&cached.atlas, &atlas)
            && &cached.context == ctx
            && cached.viewport == viewport
            && cached.pixels_per_point == pixels_per_point
            && cached.bounds == bounds
        {
            return cached.layout.clone();
        }
        let styles = self.text_styles();
        let scroll = self.panel.scroll;
        use egui::{Rect, Vec2, pos2};
        let sizes = toolkit::chrome::Chrome::of(ctx).style;
        let top = if self.content.frame.is_some() {
            sizes.title_bar_height as f32
        } else {
            0.0
        };
        let body = Rect::from_min_max(
            pos2(bounds.left(), (bounds.top() + top).min(bounds.bottom())),
            bounds.max,
        );
        let close = self.content.frame.is_some().then(|| {
            Rect::from_center_size(
                pos2(
                    bounds.right() - (sizes.pane_inset + sizes.control / 2.0) as f32,
                    bounds.top() + top / 2.0,
                ),
                Vec2::splat(sizes.control as f32),
            )
        });
        #[cfg(test)]
        work::SCENE_LAYOUTS.update(|n| n + 1);
        let mut layout = flex::layout(
            &self.content.tree,
            &self.content.lists,
            body,
            styles,
            &|id| crate::images::picture(&self.content.tree, &self.images, id),
            scroll.allocated_width(),
            flex::Measurer(ctx, &self.text),
        );
        layout.close = close;
        let layout = Arc::new(layout);
        *slot = (!installing).then(|| CachedLayout {
            content: self.content.clone(),
            atlas,
            context: ctx.clone(),
            viewport,
            pixels_per_point,
            bounds,
            layout: layout.clone(),
        });
        layout
    }

    pub fn update(&mut self, message: SceneMessage) {
        match message {
            SceneMessage::Replace(content) => {
                self.refresh(Some(content), None);
            }
            SceneMessage::Appearance(look) => self.apply_appearance(look),
            SceneMessage::Input(_, key, value) => {
                self.edits.insert(key, value);
            }
            SceneMessage::Toggle(_, key, on) => {
                self.toggles.insert(key, on);
            }
            SceneMessage::Event(..)
            | SceneMessage::Click(_)
            | SceneMessage::Context(_)
            | SceneMessage::Menu(..)
            | SceneMessage::Submit(..)
            | SceneMessage::Close
            | SceneMessage::EscapeEdge
            | SceneMessage::EdgeFocus(_)
            | SceneMessage::Tooltip(_) => {}
            SceneMessage::ForgetTip => self.hover = tip::Hover::default(),
        }
    }
}

/// The Bus event a message asks for, if its node has a handler for it:
/// `(citizen, handler, body)`.
pub fn event_of(message: &SceneMessage) -> Option<(&str, &str, Value)> {
    match message {
        SceneMessage::Event(citizen, command, body) => Some((citizen, command, body.clone())),
        SceneMessage::Click(route) => route.event("click", None),
        SceneMessage::Context(route) => route.event("context", None),
        SceneMessage::Toggle(route, _, on) => route.event("change", Some(json!(on))),
        SceneMessage::Input(route, _, value) => route.event("change", Some(json!(value))),
        SceneMessage::Submit(route, value) => route.event("submit", Some(json!(value))),
        SceneMessage::Replace(_)
        | SceneMessage::Appearance(_)
        | SceneMessage::Close
        | SceneMessage::EscapeEdge
        | SceneMessage::Menu(..)
        | SceneMessage::EdgeFocus(_)
        | SceneMessage::Tooltip(_)
        | SceneMessage::ForgetTip => None,
    }
}

#[cfg(test)]
mod icon_bench;
#[cfg(test)]
mod tests;

#[cfg(test)]
impl ui::UiProgram for SceneUi {
    ui::program_owner!(SceneUi);
    type Message = SceneMessage;
    fn setup(&mut self, ctx: &egui::Context) {
        SceneUi::setup(self, ctx);
    }
    fn show(&mut self, ui: &mut egui::Ui, emit: &mut Vec<SceneMessage>) {
        SceneUi::show(self, ui, emit);
    }
    fn update(&mut self, message: SceneMessage) {
        SceneUi::update(self, message);
    }
}
