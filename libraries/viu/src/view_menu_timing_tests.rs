use super::*;

fn input(t: f64, at: Option<(egui::Pos2, Option<bool>)>) -> egui::RawInput {
    let mut input = egui::RawInput {
        time: Some(t),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1920., 400.),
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

fn menu_alpha(shapes: &[egui::epaint::ClippedShape], below: f32) -> u8 {
    fn alpha(shape: &egui::Shape, below: f32) -> u8 {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().map(|s| alpha(s, below)).max().unwrap_or(0),
            egui::Shape::Rect(rect) if rect.rect.min.y > below => rect.fill.a(),
            _ => 0,
        }
    }
    shapes
        .iter()
        .map(|s| alpha(&s.shape, below))
        .max()
        .unwrap_or(0)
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
            let pass = std::cell::Cell::new(0);
            let draw = |ui: &mut egui::Ui| {
                pass.set(ui.ctx().current_pass_index());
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
                let mut output = ctx.run_ui(input(t, at), draw);
                if frame > 0 {
                    assert_eq!(pass.get(), 0, "shown menus need only one pass");
                }
                let alpha = menu_alpha(&output.shapes, file.y);
                output.textures_delta.clear();
                assert_eq!(toolkit::menu::current(&ctx).unwrap().menu, "File");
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
            timing_ok &= first == Some(0) && opaque.unwrap() <= if reduced { 0 } else { 5 };
            // Close through the shared command path, then inspect just one
            // frame beyond the menu exit deadline on each app-menu path.
            toolkit::menu::close(&ctx);
            ctx.run_ui(input(3.1, None), draw)
                .drop_without_applying_deltas();
            let output = ctx.run_ui(input(3.181, None), draw);
            assert_eq!(
                menu_alpha(&output.shapes, file.y),
                0,
                "menu exit must finish in 80 ms: mix={mix} reduced={reduced}"
            );
            output.drop_without_applying_deltas();
        }
    }
    assert!(
        timing_ok,
        "menus must paint on press and finish by 80 ms (immediately with reduced motion)"
    );
}

#[test]
fn topbar_input_timing_probe() {
    let source = include_str!("../../../share/scenes/topbar/scene.mix");
    let mut model = scene::parse(source).unwrap().model.unwrap();
    for item in model.as_object_mut().unwrap().values_mut() {
        if item.get("icon").is_some() {
            item["icon"] = json!("icon:menu");
        }
    }
    let mut view = SceneView::with_model(source, model).unwrap();
    let ctx = egui::Context::default();
    for t in [0., 0.1] {
        ctx.run_ui(input(t, None), |ui| drop(view.show(ui)))
            .drop_without_applying_deltas();
    }
    let [apps, clock, term] =
        ["apps_btn", "clock", "term_btn"].map(|id| view.geometry[id].center());
    let mut frame = |raw| {
        let mut events = Vec::new();
        ctx.run_ui(raw, |ui| events = view.show(ui))
            .drop_without_applying_deltas();
        events
    };
    for (t, pressed) in [(1., true), (1.1, false)] {
        let events = frame(input(t, Some((apps, Some(pressed)))));
        assert_eq!(
            events.iter().filter(|e| e.command == "apps").count(),
            usize::from(pressed)
        );
        if pressed {
            assert_eq!(
                events.iter().find(|e| e.command == "apps").unwrap().body["activation"],
                "pointer"
            );
        }
    }
    let events = frame(input(1.2, Some((clock, None))));
    for (command, node) in [("popup_hover", "clock"), ("popup_leave", "apps_btn")] {
        assert!(
            events
                .iter()
                .any(|e| e.command == command && e.body["node"] == node)
        );
    }
    assert!(
        !frame(input(1.3, Some((clock, None))))
            .iter()
            .any(|e| e.command == "popup_hover")
    );
    for (t, pressed) in [(1.4, true), (1.5, false)] {
        assert_eq!(
            frame(input(t, Some((term, Some(pressed)))))
                .iter()
                .any(|e| e.command == "term"),
            !pressed
        );
    }
    for (t, key) in [(1.6, egui::Key::Tab), (1.7, egui::Key::Space)] {
        let mut raw = input(t, None);
        raw.events.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        });
        let events = frame(raw);
        if key == egui::Key::Space {
            assert!(!events.is_empty(), "keyboard keeps click route");
        }
    }
}

#[test]
fn popup_scenes_share_menu_entrance_and_reduced_motion() {
    for source in [
        include_str!("../../../share/scenes/launcher/scene.mix"),
        include_str!("../../../share/scenes/calendar/scene.mix"),
        include_str!("../../../share/scenes/network/scene.mix"),
    ] {
        let doc = scene::parse(source).unwrap();
        let tree = scene::resolve(&doc).unwrap();
        for port in ["enter", "exit"] {
            assert_eq!(tree.nodes["root"].ports[port], "menu");
        }
    }
    // Notes uses the toast hand-over instead of scene entrance/exit motion.
    let notes = scene::parse(include_str!("../../../share/scenes/notes/scene.mix")).unwrap();
    assert_eq!(
        scene::resolve(&notes).unwrap().nodes["root"].ports["motion"],
        false
    );
    for reduced in [false, true] {
        let source = "---\nscene: 1\nname: popup\ncitizen: test\n---\n```mix\nroot:{widget:\"column\",enter:\"menu\",exit:\"menu\",background:\"#ff0000\",children:[\"text\"]}\ntext:{widget:\"text\",text:\"Popup\"}\n```\n";
        let mut view = SceneView::new(source).unwrap();
        let ctx = egui::Context::default();
        if reduced {
            ctx.global_style_mut(|s| s.animation_time = 0.);
        }
        for t in [0., 0.08] {
            let mut out = ctx.run_ui(input(t, None), |ui| drop(view.show(ui)));
            let alpha = menu_alpha(&out.shapes, -1.);
            println!("POPUP_PAINT reduced={reduced} t_s={t} alpha={alpha}");
            assert!(alpha > 0, "first visible popup frame");
            assert_eq!(alpha == 255, reduced || t == 0.08);
            out.textures_delta.clear();
        }
        for t in [1., 1.04, 1.081] {
            let mut out = ctx.run_ui(input(t, None), |ui| {
                view.motion.begin(ui);
                view.motion.end(ui);
            });
            let alpha = menu_alpha(&out.shapes, -1.);
            assert_eq!(alpha > 0, !reduced && t < 1.08, "root exit paint");
            out.textures_delta.clear();
        }
    }
}

#[test]
fn object_menu_root_inherits_to_list_rows() {
    let source = "---\nscene: 1\nname: popup\ncitizen: test\n---\n```mix\nroot:{widget:\"column\",enter:\"menu\",children:[\"list\"]}\nlist:{widget:\"list\",rows:[{id:\"one\",cells:[\"one\"]}],row:\"item\",row_height:28}\nitem:{widget:\"row\",background:\"#ff0000\",children:[\"text\"]}\ntext:{widget:\"text\",text:\"{cells[0]}\"}\n```\n";
    let paint = |source: &str| {
        let ctx = egui::Context::default();
        let mut view = SceneView::new(source).unwrap();
        let mut alpha = 0;
        for t in [0., 0.04] {
            let mut out = ctx.run_ui(input(t, None), |ui| drop(view.show(ui)));
            alpha = menu_alpha(&out.shapes, -1.);
            out.textures_delta.clear();
        }
        alpha
    };
    let alpha = paint(source);
    assert!(alpha > 20);
    let object = source.replace("enter:\"menu\"", "enter:{preset:\"menu\"}");
    assert_eq!(alpha, paint(&object));
}
