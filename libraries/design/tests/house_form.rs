// SPDX-License-Identifier: MIT OR Apache-2.0
use design::{Contrast, DesignCompileResult, DesignContext, Mode, Scheme, SourceIdentity, Style};

/// Dump every resolved colour and metric, including style tokens, pairs,
/// scales and terminal colours. Apply intentional scrollbar and menu geometry
/// changes to the retained reference before comparing.
#[test]
fn house_form_dump_is_byte_equal_to_main_tokens() {
    let after = design::parse_design_source(
        SourceIdentity::new("house-form"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let mut before = after.clone();
    before.v1.families.style = Some(
        strict::from_str(
            &include_str!("../src/defaults/legacy-styles.conf.mix")
                .replace("\"mixos\":", "\"mix\":"),
        )
        .unwrap(),
    );
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            for contrast in [Contrast::Normal, Contrast::High] {
                let resolve = |document: &design::DesignSourceDocument, style| {
                    let context = design::desktop_tint::context(
                        document,
                        DesignContext {
                            scheme,
                            mode,
                            contrast,
                            style: Some(style),
                            ..Default::default()
                        },
                    );
                    let DesignCompileResult::Success(result) =
                        design::compile_design(document, context)
                    else {
                        panic!("{scheme:?}/{mode:?}/{contrast:?} must compile");
                    };
                    (
                        result.candidate.dictionary().clone(),
                        format!(
                            "{:#?}\n{:#?}",
                            result.candidate.tables(),
                            result.candidate.typography()
                        ),
                    )
                };
                let (mut old, old_tables) = resolve(&before, Style::Adwaita);
                let (new, new_tables) = resolve(&after, design::form::Form::Mixviu.style());
                let (old_style, new_style) = (old.style.as_mut().unwrap(), new.style.unwrap());
                old_style.scroll_width = 2.0;
                old_style.scroll_width_hot = 6.0;
                old_style.scroll_allocated = 6.0;
                old_style.scroll_handle_min = 16.0;
                old_style.scroll_margin = 0.0;
                old_style.menu_separator_height = 9.2;
                // Shared Plasma metrics replacing the historical per-widget sizes.
                old_style.control_radius = 5;
                old_style.text_caption = 11.5;
                old_style.text_small = 12.0;
                old_style.text_label = 13.0;
                old_style.text_title = 14.0;
                old_style.text_heading = 18.0;
                old_style.row = 30.0;
                old_style.control = 32.0;
                old_style.pane_header = 44.0;
                old_style.tool_margin = 9.0;
                old_style.button_icon_share = 0.5;
                old_style.space_md = 8.0;
                old_style.space_sm = 4.0;
                old_style.space_snug = 6.0;
                old_style.space_roomy = 12.0;
                old_style.control_small = 24.0;
                old_style.icon_tiny = 12.0;
                old_style.icon_minor = 14.0;
                old_style.icon_small = 16.0;
                old_style.pane_footer = 30.0;
                old_style.menu_highlight_radius = 0;
                let changes: Vec<_> = old_style
                    .values()
                    .into_iter()
                    .filter(|(key, value)| new_style.values().get(key) != Some(value))
                    .map(|(key, _)| key)
                    .collect();
                assert!(changes.is_empty(), "changed style tokens: {changes:?}");
                assert_eq!(
                    [
                        new_style.scroll_handle_alpha_rest,
                        new_style.scroll_handle_alpha_hot,
                        new_style.scroll_handle_alpha_active,
                        new_style.scroll_track_alpha_rest,
                        new_style.scroll_track_alpha_hot,
                        new_style.scroll_track_alpha_active,
                    ],
                    [0.12, 0.22, 0.28, 0.03, 0.06, 0.08]
                );
                assert_eq!(
                    new_style.scroll_bars,
                    design::family::style::ScrollBars::Solid
                );
                old_style.scroll_bars = new_style.scroll_bars;
                old_style.scroll_handle_alpha_rest = new_style.scroll_handle_alpha_rest;
                old_style.scroll_handle_alpha_hot = new_style.scroll_handle_alpha_hot;
                old_style.scroll_handle_alpha_active = new_style.scroll_handle_alpha_active;
                old_style.scroll_track_alpha_rest = new_style.scroll_track_alpha_rest;
                old_style.scroll_track_alpha_hot = new_style.scroll_track_alpha_hot;
                old_style.scroll_track_alpha_active = new_style.scroll_track_alpha_active;
                // Retired styles get menu_radius from compatibility and newer
                // shared scene sizes from the live house form; the house form
                // authors both.
                assert_eq!(
                    old.defaulted
                        .get("design.v1.families.style.styles.adwaita.text_subheading")
                        .map(String::as_str),
                    Some("house-form")
                );
                old.defaulted.retain(|path, source| {
                    !path.ends_with(".menu_radius") && source != "house-form"
                });
                let old_dump = format!("{old:#?}\n{old_tables}").into_bytes();
                let new_dump = format!("{new:#?}\n{new_tables}").into_bytes();
                assert_eq!(old_dump, new_dump, "{scheme:?}/{mode:?}/{contrast:?}");
                println!(
                    "HOUSE_FORM_DUMP {scheme:?}/{mode:?}/{contrast:?} bytes={} sha256={}",
                    new_dump.len(),
                    design::source_digest(std::str::from_utf8(&new_dump).unwrap())
                );
            }
        }
    }
}
