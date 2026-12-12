// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

fn uncached(
    document: &DesignSourceDocument,
    context: DesignContext,
    all_contexts: bool,
) -> DesignCompileResult {
    compile_selected_using(document, context, all_contexts, |doc, context| {
        std::sync::Arc::new(compile_point(doc, context))
    })
}

#[test]
fn cached_exhaustive_compiles_preserve_every_scheme_and_mode_artifact_and_diagnostic() {
    let mut document = crate::parse_design_source(
        SourceIdentity::new("cache-parity"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    for scheme in Scheme::ALL {
        for mode in Mode::ALL {
            let context = DesignContext {
                scheme,
                mode,
                style: Some(crate::Style::Adwaita),
                ..Default::default()
            };
            assert_eq!(
                compile_design(&document, context.clone()),
                uncached(&document, context, true),
                "{scheme:?}/{mode:?}"
            );
        }
    }
    // The same authored source under a different label must return that
    // label's candidate and diagnostics, never the previous caller's.
    document.identity = SourceIdentity::new("cache-parity-renamed");
    assert_eq!(
        compile_design(&document, DesignContext::default()),
        uncached(&document, DesignContext::default(), true)
    );
}

#[test]
fn cached_points_keep_contrast_style_app_accent_and_tints_distinct() {
    let document = crate::parse_design_source(
        SourceIdentity::new("cache-context-inputs"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let base = DesignContext {
        scheme: Scheme::Mixos,
        ..Default::default()
    };
    for context in [
        base.clone(),
        DesignContext {
            contrast: Contrast::High,
            ..base.clone()
        },
        DesignContext {
            style: Some(crate::Style::Adwaita),
            ..base.clone()
        },
        DesignContext {
            app: Some("term".into()),
            ..base.clone()
        },
        DesignContext {
            accent: crate::AccentChoice::from_name("#663399").unwrap(),
            ..base.clone()
        },
        DesignContext {
            tints: crate::Tints {
                window_bg: Some(crate::Colour8([24, 32, 40, 128])),
                ..Default::default()
            },
            ..base
        },
    ] {
        assert_eq!(
            compile_design_context(&document, context.clone()),
            uncached(&document, context, false)
        );
    }
}
