// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Where a resolved scene mounts: an edge page, dialog seat or toast seat.

use scene::ResolvedScene;
use serde_json::{Value, json};

use crate::seat::Edge;

/// The window envelope: the document's `window` header, else the ports of a
/// `window`-family node.
pub fn mount_config(tree: &ResolvedScene) -> Option<Value> {
    tree.window.clone().or_else(|| {
        tree.nodes
            .values()
            .find(|node| node.family == "window")
            .map(|node| json!(node.ports))
    })
}

/// The mount address: the envelope's `panel` (a declared sub-panel name,
/// which may carry characters the scene-name grammar forbids), else
/// `scene-<name>`.
pub fn page_id(tree: &ResolvedScene) -> String {
    mount_config(tree)
        .as_ref()
        .and_then(|window| window["panel"].as_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("scene-{}", tree.name))
}

/// The authored edge; right when absent or unknown.
pub fn scene_edge(tree: &ResolvedScene) -> Edge {
    match mount_config(tree)
        .as_ref()
        .and_then(|w| w["edge"].as_str())
        .unwrap_or("right")
    {
        "left" => Edge::Left,
        "top" => Edge::Top,
        "bottom" => Edge::Bottom,
        _ => Edge::Right,
    }
}

/// A `kind:"dialog"` window: the centred dialog seat, never an edge page.
pub fn is_dialog(tree: &ResolvedScene) -> bool {
    mount_config(tree).is_some_and(|window| window["kind"] == "dialog")
}

/// A pointer-only overlay, independent of the dialog and edge seats.
pub fn is_toast(tree: &ResolvedScene) -> bool {
    mount_config(tree).is_some_and(|window| window["kind"] == "toast")
}

pub fn is_overlay(tree: &ResolvedScene) -> bool {
    is_dialog(tree) || is_toast(tree)
}

/// Toast width, maximum height, title and optional frame. Authored `h` is a
/// cap, not the displayed height. Toasts have no chrome by default.
#[cfg(test)]
pub fn toast_geometry(tree: &ResolvedScene) -> (f32, f32, Option<String>, bool) {
    toast_geometry_with_lengths(tree, viu::lengths::defaults())
}

pub fn toast_geometry_with_lengths(
    tree: &ResolvedScene,
    lengths: &viu::lengths::Lengths,
) -> (f32, f32, Option<String>, bool) {
    let mut config = mount_config(tree).unwrap_or(Value::Null);
    resolve_window_lengths(&mut config, lengths);
    (
        config["w"].as_f64().unwrap_or(360.0).clamp(240.0, 2048.0) as f32,
        config["h"].as_f64().unwrap_or(240.0).clamp(60.0, 2048.0) as f32,
        config["title"].as_str().map(str::to_owned),
        config["chrome"].as_bool() == Some(true),
    )
}

/// Authored dialog size (240..=2048, default 480), title, and chrome flag
/// (default true).
pub fn dialog_geometry_with_lengths(
    tree: &ResolvedScene,
    lengths: &viu::lengths::Lengths,
) -> (f32, f32, Option<String>, bool) {
    let mut config = mount_config(tree).unwrap_or(Value::Null);
    // Design metrics can intentionally be smaller than the literal-size minimum.
    let token = |key: &str| {
        config[key]
            .as_str()
            .is_some_and(|s| s.starts_with("design."))
    };
    let minimum = [
        if token("w") { 0.0 } else { 240.0 },
        if token("h") { 0.0 } else { 240.0 },
    ];
    resolve_window_lengths(&mut config, lengths);
    let size = |key: &str, min| config[key].as_f64().unwrap_or(480.0).clamp(min, 2048.0) as f32;
    (
        size("w", minimum[0]),
        size("h", minimum[1]),
        config["title"].as_str().map(str::to_owned),
        config["chrome"].as_bool() != Some(false),
    )
}

fn resolve_window_lengths(config: &mut Value, lengths: &viu::lengths::Lengths) {
    for key in ["w", "h"] {
        let mut dimension = json!({key: config[key].clone()});
        if let Err(error) = lengths.window(&mut dimension) {
            static WARN: std::sync::Once = std::sync::Once::new();
            WARN.call_once(|| tracing::warn!("{}; using default window size", error.message));
            dimension[key] = Value::Null;
        }
        if let Some(value) = config.get_mut(key) {
            *value = dimension[key].take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_window_tokens_follow_the_live_density() {
        let source = "---\nscene: 1\nname: dialog-probe\ncitizen: test\nwindow: {\"kind\":\"dialog\",\"w\":480,\"h\":\"design.tool_bar\"}\n---\n```mix\nroot: {widget: column, children: []}\n```\n";
        let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
        let normal = toolkit::Theme::embedded();
        let spacious = normal.clone().with_ui(settings::model::CommonUi {
            density: 2.0,
            ..Default::default()
        });
        let height = |theme: &toolkit::Theme| {
            dialog_geometry_with_lengths(&tree, &viu::lengths::Lengths::new(&theme.style())).1
        };
        assert!(height(&spacious) > height(&normal));
        assert_eq!(height(&spacious), spacious.style().tool_bar as f32);
    }

    #[test]
    fn unresolved_window_tokens_use_defaults_without_losing_other_dimensions() {
        let source = "---\nscene: 1\nname: fallback-probe\ncitizen: test\n---\n```mix\nroot: {widget: column, children: []}\n```\n";
        let mut tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
        for key in ["w", "h"] {
            tree.window = Some(json!({"w": 600, "h": 700}));
            tree.window.as_mut().unwrap()[key] = json!("design.unknown");
            let dialog = dialog_geometry_with_lengths(&tree, viu::lengths::defaults());
            let toast = toast_geometry(&tree);
            if key == "w" {
                assert_eq!((dialog.0, dialog.1), (480.0, 700.0));
                assert_eq!((toast.0, toast.1), (360.0, 700.0));
            } else {
                assert_eq!((dialog.0, dialog.1), (600.0, 480.0));
                assert_eq!((toast.0, toast.1), (600.0, 240.0));
            }
        }
    }

    #[test]
    fn toast_window_tokens_follow_the_live_density() {
        let source = "---\nscene: 1\nname: toast-probe\ncitizen: test\nwindow: {\"kind\":\"toast\",\"h\":\"design.tool_bar\"}\n---\n```mix\nroot: {widget: column, children: []}\n```\n";
        let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
        let normal = toolkit::Theme::embedded();
        let spacious = normal.clone().with_ui(settings::model::CommonUi {
            density: 2.0,
            ..Default::default()
        });
        let height = |theme: &toolkit::Theme| {
            toast_geometry_with_lengths(&tree, &viu::lengths::Lengths::new(&theme.style())).1
        };
        assert!(height(&spacious) > height(&normal));
        assert_eq!(height(&spacious), spacious.style().tool_bar as f32);
    }

    #[test]
    fn toast_header_and_window_node_mount_without_default_chrome() {
        for source in [
            "---\nscene: 1\nname: toast-probe\ncitizen: c\nwindow: {\"kind\":\"toast\",\"w\":10,\"h\":5000}\n---\n```mix\nroot: {widget: \"column\", children: []}\n```\n",
            "---\nscene: 1\nname: toast-probe\ncitizen: c\n---\n```mix\nroot: {widget: \"window\", kind: \"toast\", w: 10, h: 5000}\n```\n",
        ] {
            let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
            assert!(is_toast(&tree) && is_overlay(&tree) && !is_dialog(&tree));
            assert_eq!(toast_geometry(&tree), (240.0, 2048.0, None, false));
        }
        let source = "---\nscene: 1\nname: toast-probe\ncitizen: c\nwindow: {\"kind\":\"toast\",\"w\":5000,\"h\":10,\"chrome\":true,\"title\":\"Probe\"}\n---\n```mix\nroot: {widget: \"column\", children: []}\n```\n";
        let tree = scene::resolve(&scene::parse(source).unwrap()).unwrap();
        assert_eq!(
            toast_geometry(&tree),
            (2048.0, 60.0, Some("Probe".into()), true)
        );
    }
}
