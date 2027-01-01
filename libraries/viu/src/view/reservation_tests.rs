// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

fn limit_scene() -> String {
    let mut nodes = serde_json::Map::new();
    let mut groups = Vec::new();
    // Five hover rows around each label. Every ancestor searches through
    // the remaining rows when there is no primary action to stop it.
    for i in 0..333 {
        groups.push(format!("r{i}_0"));
        for depth in 0..5 {
            let child = format!("r{i}_{}", depth + 1);
            nodes.insert(
                format!("r{i}_{depth}"),
                json!({"widget":"row","children":[child],"on_hover":"over"}),
            );
        }
        nodes.insert(format!("r{i}_5"), json!({"widget":"text","text":"Label"}));
    }
    groups.push("last".into());
    nodes.insert("last".into(), json!({"widget":"text","text":"End"}));
    nodes.insert("root".into(), json!({"widget":"column","children":groups}));
    assert_eq!(nodes.len(), scene::MAX_NODES);
    format!(
        "---\nscene: 1\nname: limit\ncitizen: test\n---\n```mix\n{}\n```\n",
        Value::Object(nodes)
    )
}

fn gallery_model() -> Value {
    let mut palette = json!({
        "changes": vec![json!({"before":"#ffffff","after":"#ffffff","label":"Unchanged"}); 12],
        "neutral": vec!["#ffffff"; 11], "accent-ramp": vec!["#ffffff"; 11],
        "relation":"Normal", "fallback":"None"
    });
    for name in [
        "foreground",
        "background",
        "danger",
        "border",
        "focus",
        "link",
        "muted",
        "hover",
        "selected",
        "selected-border",
        "selected-hover",
        "selected-hover-border",
        "selected-foreground",
    ] {
        palette[name] = json!("#ffffff");
    }
    json!({"label":"Sample","panel":palette,"high":palette,"sheet":null,"sheet_height":356,
        "sheet_handle":"icon:palette","datasets":{"rows":[["Selected row"],["Hovered row"]]},
        "values":{"field":"Text field","list":0}})
}

#[test]
fn reservation_visits_stop_after_preparation() {
    let limit = limit_scene();
    // Use inline icons for the shell's two external SVGs in the app host.
    let calendar = include_str!("../../../../share/scenes/calendar/scene.mix")
        .replace(
            "mix:prefix/share/icons/mix/scalable/actions/chevron-left-symbolic.svg",
            "icon:palette",
        )
        .replace(
            "mix:prefix/share/icons/mix/scalable/actions/chevron-right-symbolic.svg",
            "icon:palette",
        );
    let mut settled = Vec::new();
    for (source, model) in [
        (
            include_str!("../../../../apps/theming-gallery/scene.mix"),
            Some(gallery_model()),
        ),
        (limit.as_str(), None),
        (calendar.as_str(), None),
    ] {
        let ctx = egui::Context::default();
        toolkit::install(&ctx, &toolkit::Theme::embedded());
        RESERVATION_VISITS.set(0);
        let mut view = SceneView::prepare(source, model).unwrap();
        let prepared = RESERVATION_VISITS.take();
        let mut frames = Vec::new();
        for _ in 0..4 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                view.show(ui);
            })
            .drop_without_applying_deltas();
            frames.push(RESERVATION_VISITS.take());
        }
        eprintln!(
            "VISITS {} nodes={} prepared={prepared} frames={frames:?}",
            view.tree.name,
            view.tree.nodes.len()
        );
        if view.tree.name == "limit" {
            assert_eq!(prepared, scene::MAX_NODES);
        }
        settled.extend_from_slice(&frames[2..]);
    }
    assert!(settled.iter().all(|&count| count == 0), "{settled:?}");
}
