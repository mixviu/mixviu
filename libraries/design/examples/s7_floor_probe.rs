use design::{DesignContext, DesignCompileResult, Scheme, Mode, Contrast, Style};
fn main() {
    let doc = design::parse_design_source(design::SourceIdentity::new("probe"), design::EMBEDDED_DEFAULT_SOURCE).unwrap();
    for scheme in Scheme::ALL {
        for mode in Mode::ALL {
            for contrast in Contrast::ALL {
                for desktop in [false, true] {
                    if desktop && !design::desktop_tint::is_family(scheme) {continue;}
                    let ctx = DesignContext {scheme, mode, contrast, style: Some(Style::Adwaita), ..Default::default()};
                    let ctx = if desktop {design::desktop_tint::context(&doc, ctx)} else {ctx};
                    let compiled = if desktop {design::compile_desktop_context(&doc, ctx.clone())} else {design::compile_design(&doc, ctx.clone())};
                    let DesignCompileResult::Success(compiled) = compiled else {panic!("compile")};
                    let d = compiled.candidate.dictionary();
                    let accent = ctx.accent.resolve(mode).or_else(|| design::resolved_accent_of(d)).unwrap().to_linear();
                    let override_accent = ctx.accent.resolve(mode).map(|c| c.to_linear());
                    let roles = design::roles::Roles::resolve_with_override(d, mode, contrast, design::scale::DEFAULT_STRENGTH, accent, override_accent);
                    if let Err(e) = roles {
                        let (_, surface, ink) = design::surface::shared(&d.colours, mode);
                        println!("FLOOR {scheme:?}/{mode:?}/{contrast:?} desktop={desktop}: {e}; surface={:?} ink={:?} accent={:?}", surface.to_srgba8(), ink.to_srgba8(), accent.to_srgba8());
                        // The authored scale is exposed; report the pairs the
                        // solver can choose, without changing its floors.
                        let scale = design::scale::Scale::authored(&d.colours).tinted(design::scale::DEFAULT_STRENGTH);
                        for i in 0..=2 {
                            let fill = scale.accent[i]; let over = scale.accent[i+1];
                            println!("CANDIDATE {i}: fill={:?} hover={:?} surface/fill={:.6} fill/hover={:.6} terminal/fill={:.6} terminal/hover={:.6}", fill.to_srgba8(), over.to_srgba8(), design::roles::ratio(surface, fill), design::roles::ratio(fill, over), design::roles::ratio(if mode==Mode::Dark {design::LinearRgba::WHITE} else {design::LinearRgba::BLACK}, fill), design::roles::ratio(if mode==Mode::Dark {design::LinearRgba::WHITE} else {design::LinearRgba::BLACK}, over));
                        }
                    }
                }
            }
        }
    }
}
