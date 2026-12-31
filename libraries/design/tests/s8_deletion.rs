// SPDX-License-Identifier: MIT OR Apache-2.0
//! Deleting authored styles must preserve the independently frozen house form.
use design::{DesignCompileResult, DesignContext, Mode, Scheme, Style};

fn compile(
    doc: &design::DesignSourceDocument,
    context: DesignContext,
) -> design::UnstampedResolvedDesign {
    match design::compile_design_context(doc, context) {
        DesignCompileResult::Success(s) => s.candidate,
        DesignCompileResult::Fatal(f) => panic!("{:?}", f.diagnostics),
    }
}

#[test]
fn s8_deletion_preserves_every_house_token_in_twelve_contexts() {
    let before = design::parse_design_source(
        design::SourceIdentity::new("frozen-before-scroll"),
        include_str!(
            "../../../services/settingsd/tests/fixtures/2026-12-11-before-610-scroll.theme.conf.mix"
        ),
    )
    .unwrap();
    let after = design::parse_design_source(
        design::SourceIdentity::new("current"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    assert!(after.v1.families.chrome.as_ref().unwrap().roles.is_empty());
    assert!(after.v1.families.style.as_ref().unwrap().styles.is_empty());
    for scheme in Scheme::REVISION_ONE {
        for mode in Mode::ALL {
            let context = DesignContext {
                scheme,
                mode,
                style: Some(Style::Adwaita),
                ..Default::default()
            };
            let mut expected = compile(&before, context.clone())
                .dictionary()
                .style
                .unwrap();
            // Apply the quiet solid bars with the Craft geometry.
            expected.scroll_bars = design::family::style::ScrollBars::Solid;
            expected.scroll_width = 2.0;
            expected.scroll_width_hot = 6.0;
            expected.scroll_allocated = 6.0;
            expected.scroll_handle_min = 16.0;
            expected.scroll_margin = 0.0;
            expected.scroll_handle_alpha_rest = 0.12;
            expected.scroll_handle_alpha_hot = 0.22;
            expected.scroll_handle_alpha_active = 0.28;
            expected.scroll_track_alpha_rest = 0.03;
            expected.scroll_track_alpha_hot = 0.06;
            expected.scroll_track_alpha_active = 0.08;
            // The Craft app menu pass updates these lengths in the house form.
            expected.menu_separator_height = 9.2;
            // Shared Plasma metrics replacing the historical per-widget sizes.
            expected.control_radius = 5;
            expected.text_caption = 11.5;
            expected.text_small = 12.0;
            expected.text_label = 13.0;
            expected.text_title = 14.0;
            expected.text_heading = 18.0;
            expected.row = 30.0;
            expected.control = 32.0;
            expected.pane_header = 44.0;
            expected.tool_margin = 9.0;
            expected.button_icon_share = 0.5;
            expected.space_md = 8.0;
            expected.space_sm = 4.0;
            expected.space_snug = 6.0;
            expected.space_roomy = 12.0;
            expected.control_small = 24.0;
            expected.icon_tiny = 12.0;
            expected.icon_minor = 14.0;
            expected.icon_small = 16.0;
            expected.pane_footer = 30.0;
            expected.menu_highlight_radius = 0;
            // Compact Craft control geometry adopted after the frozen fixture.
            expected.checkbox_box = 16.0;
            expected.toggle_box_radius = 3.0;
            expected.rail = 50.0;
            expected.rail_button = 36.0;
            expected.switch_track_w = 32.0;
            expected.switch_track_h = 16.0;
            expected.toggle_knob = 6.0;
            expected.toggle_knob_inset = 8.0;
            expected.toggle_tick = 1.5;
            expected.slider_knob_studio = 6.0;
            expected.slider_width = 128.0;
            expected.value_width = 72.0;
            // The Craft dialog and document tab tokens have their own defaults.
            expected.tabs_pro_close = 16.0;
            expected.tabs_pro_close_from_right = 20.0;
            expected.tabs_pro_pad = 44.0;
            expected.tabs_studio_close_from_right = 20.0;
            assert_eq!(
                compile(&after, context.clone()).dictionary().style.unwrap(),
                expected,
                "{scheme:?}/{mode:?} retired spelling"
            );
            assert_eq!(
                compile(
                    &after,
                    DesignContext {
                        style: None,
                        ..context
                    }
                )
                .dictionary()
                .style
                .unwrap(),
                expected,
                "{scheme:?}/{mode:?} form binding"
            );
        }
    }
}
