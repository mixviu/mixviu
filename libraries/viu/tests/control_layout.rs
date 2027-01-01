// SPDX-License-Identifier: MIT OR Apache-2.0
use egui::{Color32, Rect, Shape, Ui, vec2};
use serde_json::json;
use toolkit::button::SceneButton;
use viu::widgets::{Widget, Widgets};

fn hint(ui: &mut Ui) {
    let mut label = Widget::new(
        "hint",
        "label",
        "",
        json!("Choose a document from the list to read it here, or start a new document."),
    );
    label.properties = json!({"weak":true,"wrap":true,"align":"center","centered_justified":true});
    let mut widgets = Widgets::default();
    widgets.begin_frame();
    widgets.widget(ui, &label, &json!({}));
    widgets.finish_frame().unwrap();
}

fn documents(ui: &mut Ui) {
    let tabs = ["Notes", "Plan"].map(|name| toolkit::tabs::DocTab {
        title: name.into(),
        name: name.into(),
        ..Default::default()
    });
    toolkit::tabs::documents(ui, egui::Id::unique("tabs"), &tabs, 0, None);
}

const LAUNCHER: &str = include_str!("../../../share/scenes/launcher/scene.mix");
const VOLUME: &str = include_str!("../../../share/scenes/volume/scene.mix");

fn buttons(ui: &mut Ui, source: &str, ids: &[&str]) -> Vec<Rect> {
    let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
    ui.horizontal(|ui| {
        ids.iter()
            .map(|id| {
                let ports = &tree.nodes[*id].ports;
                let button = SceneButton::parse(|key| ports.get(key));
                let layout = button.inline_layout(ui, f32::INFINITY);
                button.inline(ui, layout).rect
            })
            .collect()
    })
    .inner
}

fn chips(ui: &mut Ui) -> Vec<Rect> {
    buttons(ui, LAUNCHER, &["tab_mixviu", "tab_craft", "tab_other"])
}

fn volume(ui: &mut Ui, prefix: &str) -> Vec<Rect> {
    buttons(
        ui,
        VOLUME,
        &["down", "up", "mute"]
            .map(|action| format!("{prefix}_{action}"))
            .each_ref()
            .map(String::as_str),
    )
}

fn theme(mode: design::Mode, text_scale: f64) -> toolkit::Theme {
    toolkit::Theme::for_context(design::DesignContext {
        mode,
        ..Default::default()
    })
    .with_ui(settings::model::CommonUi {
        text_scale,
        ..Default::default()
    })
}

#[test]
fn wrapped_hint_has_centred_lines_and_pane_insets() {
    for scale in [1., 1.5] {
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &theme(design::Mode::Light, scale));
        let mut pane = Rect::NOTHING;
        let mut inset = 0.;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(320., 220.))),
                ..Default::default()
            },
            |ui| {
                pane = ui.available_rect_before_wrap();
                inset = f32::from(toolkit::panel::inset(ui));
                hint(ui);
            },
        );
        out.textures_delta.clear();
        let text = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Text(t) => Some(t),
                _ => None,
            })
            .unwrap();
        let g = &text.galley;
        let rect = g.rect.translate(text.pos.to_vec2());
        eprintln!(
            "scale {scale} {pane:?} {rect:?} justify {} inset {inset}",
            g.job.justify
        );
        assert!(g.rows.len() > 1 && !g.job.justify);
        assert_eq!(g.job.halign, egui::Align::Center);
        assert!(rect.center().distance(pane.center()) <= 1.);
        assert!(rect.width() <= pane.width() - 2. * inset + 1.);
    }
}

#[test]
fn selected_document_is_at_least_as_legible_as_its_neighbour() {
    use design::roles::{from_bytes, ratio};
    let mut minimum = f64::INFINITY;
    let mut weaker = 0;
    for scheme in design::Scheme::ALL {
        for mode in design::Mode::ALL {
            for contrast in design::Contrast::ALL {
                let ctx = egui::Context::default();
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    contrast,
                    ..Default::default()
                });
                toolkit::install(&ctx, &theme);
                let mut out = ctx.run_ui(Default::default(), documents);
                out.textures_delta.clear();
                let contrast_at = |name: &str| {
                    let text = out
                        .shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            Shape::Text(t) if t.galley.text() == name => Some(t),
                            _ => None,
                        })
                        .unwrap();
                    let fill = out
                        .shapes
                        .iter()
                        .rev()
                        .find_map(|s| match &s.shape {
                            Shape::Rect(r)
                                if r.rect.contains(text.pos) && r.fill != Color32::TRANSPARENT =>
                            {
                                Some(r.fill)
                            }
                            _ => None,
                        })
                        .unwrap();
                    ratio(
                        from_bytes(text.fallback_color.to_array()),
                        from_bytes(fill.to_array()),
                    )
                };
                let active = contrast_at("Notes");
                let other = contrast_at("Plan");
                minimum = minimum.min(active);
                weaker += usize::from(active < other);
                eprintln!("{scheme:?} {mode:?} {contrast:?} {active:.3} / {other:.3}");
            }
        }
    }
    assert!(
        minimum >= 7. && weaker == 0,
        "minimum {minimum}, weaker {weaker}"
    );
}

fn faces(draw: impl Fn(&mut Ui) -> Vec<Rect>) -> Vec<Option<u8>> {
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    let mut rects = Vec::new();
    let mut out = ctx.run_ui(Default::default(), |ui| rects = draw(ui));
    out.textures_delta.clear();
    rects
        .iter()
        .map(|rect| {
            out.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Rect(r) if r.rect == *rect && r.fill != Color32::TRANSPARENT => {
                    Some(r.corner_radius.nw)
                }
                _ => None,
            })
        })
        .collect()
}

#[test]
fn launcher_fills_only_the_current_choice_at_rest() {
    let painted = faces(chips);
    assert!(matches!(&painted[..], [Some(_), None, None]), "{painted:?}");
}

#[test]
fn volume_rows_use_one_button_shape() {
    for prefix in ["vo", "vi", "vs"] {
        let radii = faces(|ui| volume(ui, prefix));
        assert!(
            radii[0].is_some() && radii.iter().all(|r| *r == radii[0]),
            "{prefix} {radii:?}"
        );
    }
}

#[test]
#[ignore = "requires a wgpu adapter and an output directory"]
fn render_control_examples() {
    let dir = std::path::PathBuf::from(std::env::var_os("CONTROL_PICTURES").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    for mode in design::Mode::ALL {
        for scale in [1., 1.5] {
            for (part, height) in [
                ("hint", 220.),
                ("tabs", 80.),
                ("chips", 80.),
                ("volume", 80.),
            ] {
                let mut harness = egui_kittest::Harness::builder()
                    .with_size(vec2(340., height))
                    .with_accessibility_check(false)
                    .with_context_setup(move |ctx| toolkit::install(ctx, &theme(mode, scale)))
                    .wgpu()
                    .build_ui(move |ui| match part {
                        "hint" => hint(ui),
                        "tabs" => documents(ui),
                        "chips" => {
                            chips(ui);
                        }
                        _ => {
                            volume(ui, "vo");
                        }
                    });
                harness.run_steps(3);
                harness
                    .render()
                    .unwrap()
                    .save(dir.join(format!("{part}-{mode:?}-{scale}.png")))
                    .unwrap();
            }
        }
    }
}
