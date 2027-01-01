// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use decor::{ChromeStyle, ChromeTheme, Palette};
use settings::view::View;
use settings::{Diagnostic, Snapshot};
use std::sync::Arc;

pub(crate) fn same_look(a: Option<&Arc<Look>>, b: Option<&Arc<Look>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}
use toolkit::theme::Theme;
#[derive(Clone, Debug)]
pub struct Look {
    pub theme: Arc<Theme>,
    /// Scene geometry follows the existing session look's modifiers and tunes.
    pub length_style: design::ResolvedStyle,
    pub text_scale: f32,
    pub window_style: ChromeStyle,
    native: decor::appearance::Look,
    panel: std::sync::OnceLock<Arc<crate::view::PanelStyle>>,
}
pub fn build(snapshot: &Snapshot) -> Result<Look, Diagnostic> {
    let native = decor::appearance::build(snapshot)?;
    let theme: Theme = (*native.theme).clone().into();
    let look = settings::view::Look::of(&snapshot.values);
    let lengths = toolkit::session_look::look_or(&look, None, &theme);
    let length_style = lengths.style();
    // Keep scene measurement and native widgets on the very same theme.
    // The shell installs its own text scale below.
    let mut ui = lengths.ui().clone();
    ui.text_scale = theme.ui().text_scale;
    let theme = lengths.with_ui(ui);
    Ok(Look {
        theme: Arc::new(theme),
        length_style,
        text_scale: native.text_scale,
        window_style: native.window_style,
        native,
        panel: Default::default(),
    })
}
impl Look {
    pub(crate) fn panel(&self) -> &Arc<crate::view::PanelStyle> {
        self.panel
            .get_or_init(|| Arc::new(crate::view::PanelStyle::new(self.theme.clone())))
    }
    pub fn chrome(&self, style: ChromeStyle) -> ChromeTheme {
        self.native.chrome(style)
    }
    pub fn palette(&self, _dialog: bool) -> Palette {
        self.panel().palette
    }
}
pub(crate) fn page(theme: &Theme, _dialog: bool) -> Palette {
    Palette::from_roles(&toolkit::style::roles(theme))
}
pub(crate) fn install(ctx: &egui::Context, theme: &Theme, text_scale: f32, dialog: bool) {
    install_with_palette(ctx, theme, text_scale, page(theme, dialog));
}

pub(crate) fn install_with_palette(
    ctx: &egui::Context,
    theme: &Theme,
    text_scale: f32,
    palette: Palette,
) {
    let mut ui = theme.ui().clone();
    ui.text_scale *= f64::from(text_scale);
    let scaled = theme.clone().with_ui(ui);
    toolkit::install(ctx, &scaled);
    let fill = crate::view::colour(palette.base.surface);
    let ink = crate::view::colour(palette.base.foreground);
    ctx.global_style_mut(|style| {
        style.visuals.panel_fill = fill;
        style.visuals.window_fill = fill;
        style.visuals.override_text_color = Some(ink);
    });
}

#[cfg(test)]
pub(crate) fn fixture(mode: &str, scale: f64) -> Arc<Look> {
    let mut desktop = settings::Desktop::default();
    desktop.appearance.mode = mode.into();
    desktop.ui.text_scale = scale;
    Arc::new(build(&snapshot_of(desktop)).unwrap())
}

#[cfg(test)]
pub(crate) fn body_size_fixture(scale: f64) -> Arc<Look> {
    let mut desktop = settings::Desktop::default();
    desktop.appearance.mode = "dark".into();
    desktop.ui.text_scale = scale;
    let mut snapshot = snapshot_of(desktop);
    snapshot
        .values
        .insert("tune.style.body_size".into(), serde_json::json!(14.667));
    Arc::new(build(&snapshot).unwrap())
}

/// The snapshot settingsd serves for `desktop` once migrated: its v2
/// values (key space v2 §4.1), resolved and projected as schema 3 carries
/// them.
#[cfg(test)]
pub(crate) fn snapshot_of(desktop: settings::Desktop) -> Snapshot {
    let values = settings::migrate::migrate(&desktop).unwrap().values;
    let effective =
        settings::resolve::values::resolve(&values, settings::EMBEDDED_DEFAULT_SOURCE).unwrap();
    Snapshot {
        schema: settings::SCHEMA,
        interpretation_revision: settings::interpretation_revision(),
        binding: settings::Binding {
            instance: "desktop".into(),
            profile: "test".into(),
        },
        incarnation: "test".into(),
        revision: settings::Revision(1),
        design_revision: settings::Revision(1),
        source_digest: settings::source_digest(settings::EMBEDDED_DEFAULT_SOURCE),
        desktop: settings::migrate::reverse(&values).desktop,
        effective,
        values,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_body_text_is_22_points_at_one_and_a_half() {
        let look = body_size_fixture(1.5);
        let source = "---\nscene: 1\nname: body\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [text, button]}\ntext: {widget: text, text: Body, size: \"design.body_size\"}\nbutton: {widget: button, label: Save}\n```\n";
        let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let mut view = crate::view::SceneUi::with_look(
            Arc::new(crate::view::Content {
                tree,
                lists,
                revision: 1,
                frame: None,
                dialog: false,
            }),
            look,
        );
        let ctx = egui::Context::default();
        view.setup(&ctx);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            view.show(ui, &mut Vec::new());
        });
        output.textures_delta.clear();
        for label in ["Body", "Save"] {
            let size = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        Some(text.galley.job.sections[0].format.font_id.size)
                    }
                    _ => None,
                })
                .unwrap();
            assert!((size - 22.0).abs() < 0.001, "{label}: {size}");
        }
    }

    #[test]
    fn scene_measurement_and_paint_share_widget_tunes() {
        let mut snapshot = snapshot_of(settings::Desktop::default());
        let changes = ["control", "dialog_button_min", "tooltip_min_height"]
            .map(|key| (format!("tune.style.{key}"), 42.into()))
            .into();
        snapshot.values = settings::registry::apply(&snapshot.values, &changes, &[]).unwrap();
        snapshot.effective =
            settings::resolve::values::resolve(&snapshot.values, settings::EMBEDDED_DEFAULT_SOURCE)
                .unwrap();
        let look = build(&snapshot).unwrap();
        let ctx = egui::Context::default();
        install(&ctx, &look.theme, look.text_scale, false);
        let installed = toolkit::chrome::Chrome::of(&ctx);
        for style in [&look.length_style, installed.style.as_ref()] {
            assert_eq!(style.control, 42.);
            assert_eq!(style.dialog_button_min, 42.);
            assert_eq!(style.tooltip_min_height, 42.);
        }
    }

    #[test]
    fn pages_and_dialogs_use_the_resolved_surface_and_ink_in_every_context() {
        for scheme in design::Scheme::REVISION_ONE {
            for mode in design::Mode::ALL {
                let theme = Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let roles = toolkit::style::roles(&theme);
                for dialog in [false, true] {
                    let palette = page(&theme, dialog);
                    for (actual, name) in [
                        (palette.base.surface, "surface"),
                        (palette.base.foreground, "ink"),
                        (palette.border, "border"),
                        (palette.ring, "focus"),
                    ] {
                        assert_eq!(
                            crate::view::colour(actual).to_srgba_unmultiplied(),
                            roles.colour(name).unwrap().to_srgba8(),
                            "{scheme:?}/{mode:?}/{dialog}/{name}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn snapshot_colour_family_supplies_the_scene_host_accent() {
        let mut snapshot = snapshot_of(settings::Desktop::default());
        for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
            snapshot.values.remove("appearance.scheme");
            if scheme != "mono" {
                snapshot
                    .values
                    .insert("appearance.scheme".into(), scheme.into());
            }
            snapshot.effective = settings::resolve::values::resolve(
                &snapshot.values,
                settings::EMBEDDED_DEFAULT_SOURCE,
            )
            .unwrap();
            let look = build(&snapshot).unwrap();
            let document = design::parse_design_source(
                design::SourceIdentity::new("scene-family-accent-input"),
                settings::EMBEDDED_DEFAULT_SOURCE,
            )
            .unwrap();
            let context = design::DesignContext {
                scheme: design::Scheme::from_name(scheme).unwrap(),
                mode: design::Mode::from_name(&snapshot.effective["desktop"].mode).unwrap(),
                ..Default::default()
            };
            let design::DesignCompileResult::Success(authored) =
                design::compile_design_context(&document, context.clone())
            else {
                panic!("authored family")
            };
            assert_eq!(look.theme.scheme().name(), scheme);
            assert_eq!(
                look.theme.accent().unwrap().to_srgba8(),
                design::desktop_palette::family_colour(
                    context.scheme,
                    authored.candidate.dictionary().colours.primitives["palette.accent.default"],
                    false,
                )
                .to_srgba8()
            );
        }
    }

    #[test]
    fn unknown_and_out_of_range_tunes_keep_known_tunes_and_look() {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.scheme = "forest".into();
        let mut base = snapshot_of(desktop);
        base.values.insert("tune.style.radius".into(), 5.into());
        base.values
            .insert("tune.chrome.accent".into(), "#336699".into());
        base.effective =
            settings::resolve::values::resolve(&base.values, settings::EMBEDDED_DEFAULT_SOURCE)
                .unwrap();

        let mut unknown = base.clone();
        unknown
            .values
            .insert("tune.style.no_such_size_viu".into(), 32.into());
        let look = build(&unknown).expect("unknown tune must not reject viu look");
        assert_eq!(look.theme.scheme(), design::Scheme::Forest);
        assert_eq!(look.length_style.radius, 5);

        let mut out_of_range = base;
        out_of_range
            .values
            .insert("tune.style.space_md".into(), 9999.into());
        let look = build(&out_of_range).expect("out-of-range tune must not reject viu look");
        assert_eq!(look.theme.scheme(), design::Scheme::Forest);
        assert_eq!(look.length_style.radius, 5);
    }
}
