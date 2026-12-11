// SPDX-License-Identifier: MIT OR Apache-2.0
// Disposable S7 discovery probe; this branch must never land.
use design::{DesignCompileResult, DesignContext, Mode, Scheme, SrgbColour, Style};
use std::collections::BTreeMap;

fn main() {
    let document = design::parse_design_source(
        design::SourceIdentity::new("s7-export-probe"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    // The existing S7a renderer aliases. Field uses control here because
    // exportd's field is a resting control, not the editor's text surface.
    let aliases = [
        ("chrome", "surface"),
        ("canvas", "surface"),
        ("canvas_dot", "separator"),
        ("dock", "surface"),
        ("card", "surface"),
        ("card_border", "border"),
        ("tab_strip", "surface"),
        ("field", "control"),
        ("field_border", "border.strong"),
        ("hover", "hover"),
        ("pressed", "pressed"),
        ("row_selected", "selected"),
        ("text", "ink"),
        ("text_dim", "ink.muted"),
        ("text_faint", "ink.faint"),
        ("icon", "icon"),
        ("accent", "accent"),
        ("accent_soft", "selected"),
        ("accent_border", "accent"),
        ("accent_text", "selected.ink"),
        ("menu_highlight", "highlight"),
        ("menu_highlight_text", "highlight.ink"),
        ("separator", "separator"),
        ("shadow", "shadow"),
        ("scrim", "scrim"),
        ("primary_bg", "accent"),
        ("primary_text", "on.accent"),
        ("danger", "danger"),
        ("warning", "warning"),
        ("caption_close", "danger"),
        ("caption_close_text", "on.accent"),
    ];
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            let context = DesignContext {
                scheme,
                mode,
                style: Some(Style::Adwaita),
                ..Default::default()
            };
            let exported = design::palette::desktop_palette(
                &document,
                &context,
                &Default::default(),
                &Default::default(),
            )
            .unwrap();
            let live = design::desktop_tint::context(&document, context);
            let DesignCompileResult::Success(compiled) =
                design::compile_desktop_context(&document, live.clone())
            else {
                panic!("compile {scheme:?}/{mode:?}");
            };
            let d = compiled.candidate.dictionary();
            let accent = live.accent.resolve(mode).unwrap().to_linear();
            let resolved = design::roles::Roles::resolve_with_override(
                d,
                mode,
                live.contrast,
                design::scale::DEFAULT_STRENGTH,
                accent,
                Some(accent),
            )
            .unwrap();
            let projected: BTreeMap<String, SrgbColour> = aliases
                .iter()
                .map(|(old, new)| {
                    (
                        (*old).to_owned(),
                        SrgbColour::from_linear(resolved.colour(new).unwrap()),
                    )
                })
                .collect();
            let flat = design::palette::flat(&projected);
            assert_eq!(exported.flat.len(), aliases.len());
            for (old, new) in aliases {
                let before = exported.flat[old].to_hex();
                let after = flat[old].to_hex();
                let matching: Vec<_> = resolved
                    .values
                    .iter()
                    .filter(|(_, r)| r.colour.to_srgba8() == exported.flat[old].to_srgba8())
                    .map(|(key, _)| *key)
                    .collect();
                if before != after {
                    println!("EXPORT_DIFF {scheme:?}/{mode:?} {old}->{new}: {before} -> {after}; exact_roles={matching:?}");
                }
            }
            println!(
                "EXPORT_CHECKED {scheme:?}/{mode:?}: flat={} gtk={} qt={}/{}/{}",
                exported.flat.len(),
                exported.toolkit.gtk.len(),
                exported.toolkit.qt.active.len(),
                exported.toolkit.qt.inactive.len(),
                exported.toolkit.qt.disabled.len(),
            );
        }
    }
}
