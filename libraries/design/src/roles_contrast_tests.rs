// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::{DesignCompileResult, DesignContext, Scheme, SourceIdentity};

fn document() -> crate::DesignSourceDocument {
    crate::parse_design_source(SourceIdentity::new("contrast-test"), crate::EMBEDDED_DEFAULT_SOURCE)
        .unwrap()
}

#[test]
fn shipped_roles_golden() {
    use sha2::{Digest, Sha256};
    let doc = document();
    let mut digest = Sha256::new();
    for scheme in [Scheme::Ocean, Scheme::Crimson, Scheme::Stone, Scheme::Forest, Scheme::Sunset, Scheme::Mono] {
        for mode in [Mode::Light, Mode::Dark] {
            for contrast in [Contrast::Normal, Contrast::High] {
                for desktop in [false, true] {
                    let context = DesignContext { scheme, mode, contrast, ..Default::default() };
                    let result = if desktop { crate::compile_desktop_context(&doc, context) } else { crate::compile_design(&doc, context) };
                    let DesignCompileResult::Success(compiled) = result else { panic!("{result:?}") };
                    let d = compiled.candidate.dictionary();
                    let accent = crate::resolved_accent_of(d).unwrap().to_linear();
                    for strength in crate::scale::STRENGTHS {
                        let roles = Roles::resolve(d, mode, contrast, strength, accent).unwrap();
                        for (name, role) in &roles.values {
                            digest.update(name.as_bytes());
                            digest.update(role.colour.to_srgba8());
                        }
                        for ramp in [roles.scale.neutral, roles.scale.accent] {
                            for colour in ramp { digest.update(colour.to_srgba8()); }
                        }
                        for role in [roles.selection.fill, roles.selection.hover, roles.selection.ink, roles.selection.border, roles.selection.hover_border] {
                            digest.update(role.colour.to_srgba8());
                        }
                    }
                }
            }
        }
    }
    println!("SHIPPED_ROLES_GOLDEN={:x}", digest.finalize());
}
