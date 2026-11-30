use super::*;

fn input(t: f64, at: Option<(egui::Pos2, Option<bool>)>) -> egui::RawInput {
    let mut input = egui::RawInput {
        time: Some(t),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000., 400.),
        )),
        ..Default::default()
    };
    if let Some((pos, pressed)) = at {
        input.events.push(egui::Event::PointerMoved(pos));
        if let Some(pressed) = pressed {
            input.events.push(egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            });
        }
    }
    input
}

fn menu_alpha(ctx: &egui::Context) -> u8 {
    let layers = ctx.memory(|m| {
        m.layer_ids()
            .filter(|l| l.order == egui::Order::Foreground)
            .collect::<Vec<_>>()
    });
    ctx.graphics_mut(|g| {
        let mut alpha = 0;
        for layer in layers {
            if let Some(list) = g.get(layer) {
                for shape in list.all_entries() {
                    if let egui::Shape::Rect(rect) = &shape.shape {
                        alpha = alpha.max(rect.fill.a());
                    }
                }
            }
        }
        alpha
    })
}

#[test]
fn native_and_mix_menu_press_fade_and_hover_timing() {
    let mut timing_ok = true;
    for mix in [false, true] {
        for reduced in [false, true] {
            let ctx = egui::Context::default();
            toolkit::install(&ctx, &toolkit::Theme::embedded());
            if reduced {
                ctx.global_style_mut(|s| s.animation_time = 0.);
            }
            let menus = ["File", "Edit"].map(|title| toolkit::menu::Menu {
                title: title.into(),
                entries: vec![toolkit::menu::Entry::Row(toolkit::menu::Row::command(
                    "test", "Command", None, true,
                ))],
            });
            let data = json!([{"label":"File","children":[{"id":"file","label":"Command"}]}, {"label":"Edit","children":[{"id":"edit","label":"Command"}]}]);
            let draw = |ui: &mut egui::Ui| {
                if mix {
                    crate::native_menu::draw(ui, &data, false, None);
                } else {
                    ui.horizontal(|ui| {
                        toolkit::menu::bar(ui, &menus);
                    });
                }
            };
            let mut warm = ctx.run_ui(input(0., None), draw);
            let title = |name: &str| {
                warm.shapes
                    .iter()
                    .find_map(|s| {
                        if let egui::Shape::Text(t) = &s.shape {
                            (t.galley.text() == name).then(|| t.pos + t.galley.size() / 2.)
                        } else {
                            None
                        }
                    })
                    .unwrap()
            };
            let file = title("File");
            let edit = title("Edit");
            warm.textures_delta.clear();
            let mut first = None;
            let mut opaque = None;
            for frame in 0..=65 {
                let t = 1. + f64::from(frame) / 60.;
                let at = (frame == 0).then_some((file, Some(true)));
                ctx.run_ui(input(t, at), draw)
                    .drop_without_applying_deltas();
                assert_eq!(toolkit::menu::current(&ctx).unwrap().menu, "File");
                let alpha = menu_alpha(&ctx);
                if alpha > 0 {
                    first.get_or_insert(frame);
                }
                if alpha == 255 {
                    opaque.get_or_insert(frame);
                }
            }
            ctx.run_ui(input(3., Some((edit, Some(false)))), draw)
                .drop_without_applying_deltas();
            assert_eq!(
                toolkit::menu::current(&ctx).unwrap().menu,
                "Edit",
                "hover switch in one frame"
            );
            println!(
                "MENU_PATH mix={mix} reduced={reduced} visible_frame={first:?} opaque_frame={opaque:?} hover_frames=0"
            );
            timing_ok &= first == Some(0) && opaque.unwrap() <= if reduced { 0 } else { 5 };
        }
    }
    assert!(timing_ok, "menus must paint on press and finish by 80 ms (immediately with reduced motion)");
}

#[test]
fn topbar_input_timing_probe() {
    let mut view = SceneView::new(include_str!("../../../share/scenes/topbar/scene.mix")).unwrap();
    let ctx = egui::Context::default();
    for t in [0., 0.1] {
        ctx.run_ui(input(t, None), |ui| {
            view.show(ui);
        })
        .drop_without_applying_deltas();
    }
    let at = view.geometry["apps_btn"].center();
    for (t, pressed) in [(1., true), (1.1, false)] {
        let mut events = Vec::new();
        ctx.run_ui(input(t, Some((at, Some(pressed)))), |ui| {
            events = view.show(ui);
        })
        .drop_without_applying_deltas();
        println!(
            "TOPBAR_INPUT t_ms={} pressed={pressed} commands={:?}",
            t * 1000.,
            events.iter().map(|e| &e.command).collect::<Vec<_>>()
        );
        assert_eq!(events.iter().any(|e| e.command == "apps"), !pressed);
    }
}
