use super::*;

/// The tint of the one icon a scene paints, with `color` as authored.
fn icon_tint(ctx: &egui::Context, color: &str) -> Color32 {
    let mut view = SceneView::new(&format!(
        "---\nscene: 1\nname: icon-test\ncitizen: test\n---\n```mix\n{{root:{{widget:\"image\",src:\"icon:check\",w:24,h:24{color}}}}}\n```\n"
    ))
    .unwrap();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert!(view.show(ui).is_empty());
    });
    output.textures_delta.clear();
    let tints: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.brush.is_some() => Some(rect.fill),
            _ => None,
        })
        .collect();
    assert_eq!(tints.len(), 1, "one icon painted");
    tints[0]
}

fn tinted(ctx: &egui::Context, colour: Color32) -> Color32 {
    let mask = ctx
        .data(|d| d.get_temp::<(f32, [u8; 4])>(egui::Id::unique("viu-icon-style")))
        .map_or([255; 4], |(_, mask)| mask);
    let [r, g, b, a] = ::icons::tint(colour.to_array(), mask);
    Color32::from_rgba_premultiplied(r, g, b, a)
}

#[test]
fn symbolic_icons_use_their_authored_colour() {
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    let role = Color32::from_rgb(12, 200, 90);
    let selected = Color32::from_rgb(3, 4, 5);
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("viu-design-colours"),
            std::sync::Arc::new(BTreeMap::from([
                ("panel.selected-foreground".to_string(), selected),
                ("status.good".to_string(), role),
            ])),
        );
    });
    // Real sessions tint through a mask; the default has none.
    for mask in [None, Some([255, 255, 255, 128])] {
        if let Some(mask) = mask {
            crate::icons::install_style(&ctx, 2.0, mask);
        }
        check(&ctx, selected, role);
    }
}

fn check(ctx: &egui::Context, selected: Color32, role: Color32) {
    let ink = icon_tint(ctx, "");
    assert_eq!(
        icon_tint(ctx, ",color:\"#ff8000\""),
        tinted(ctx, Color32::from_rgb(255, 128, 0))
    );
    assert_eq!(
        icon_tint(ctx, ",color:\"panel.selected-foreground\""),
        tinted(ctx, selected)
    );
    assert_eq!(
        icon_tint(ctx, ",color:\"design.status.good\""),
        tinted(ctx, role)
    );
    let selection = ctx.global_style().visuals.selection.bg_fill;
    assert_eq!(
        icon_tint(ctx, ",color:\"design.selection.background\""),
        tinted(ctx, selection)
    );
    for unknown in [
        "",
        "orange",
        "panel.nothing",
        "design.nothing",
        "selection.background",
    ] {
        assert_eq!(icon_tint(ctx, &format!(",color:\"{unknown}\"")), ink);
    }
}
