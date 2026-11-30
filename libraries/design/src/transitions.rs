// SPDX-License-Identifier: MIT OR Apache-2.0
//! Add-only interpretation transitions. A new revision must declare every step.
#[derive(Clone, Debug)]
pub enum Operation {
    Add { map: &'static str, role: &'static str },
}
#[derive(Clone, Debug)]
pub struct Transition {
    pub from: u32,
    pub operations: Vec<Operation>,
}
pub fn declared() -> Vec<Transition> { vec![] }
/// Validate the complete table, including steps outside the requested interval.
pub fn chain(from: u32, to: u32, table: &[Transition]) -> Result<Vec<&Transition>, String> {
    if from == 0 || from > to {
        return Err(format!("interpretation revision {from} cannot open under {to}"));
    }
    let mut paths = std::collections::BTreeSet::new();
    for step in table {
        if step.from == 0 || step.from >= to {
            return Err(format!("design transition {} exceeds interpretation revision {to}", step.from));
        }
        for Operation::Add { map, role } in &step.operations {
            if !matches!(*map, "non_text" | "pairs") || role.is_empty()
                || !role.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || !paths.insert((*map, *role)) {
                return Err(format!("invalid or repeated Add design.{map}.{role}"));
            }
        }
    }
    for revision in 1..to {
        if table.iter().filter(|step| step.from == revision).count() != 1 {
            return Err(format!("design transition {revision} -> {} missing or duplicated", revision + 1));
        }
    }
    Ok((from..to).map(|revision| table.iter().find(|step| step.from == revision).unwrap()).collect())
}

/// Test compiler specimen copied from #356's derivation; never changes normal
/// compilation or the shipped interpretation revision.
#[cfg(feature = "test-design")]
pub fn test_window_border(ring: [f64;4], title: [f64;4]) -> [f64;4] {
    use crate::colour_model::derivation::{linear_srgb_to_oklch, oklch_to_linear_srgb};
    let rgba = |v: [f64;4]| crate::LinearRgba { red:v[0], green:v[1], blue:v[2], alpha:v[3] };
    let (l,c,h) = linear_srgb_to_oklch(rgba(ring));
    let (title_l,_,_) = linear_srgb_to_oklch(rgba(title));
    let v = oklch_to_linear_srgb(l*0.8+title_l*0.2,c*0.5,h,1.0).unwrap();
    [v.red,v.green,v.blue,v.alpha]
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_chain_through_binary_revision() {
        chain(1, crate::INTERPRETATION_REVISION, &declared()).unwrap();
    }
    #[test]
    fn skipped_duplicate_and_future_steps_refuse() {
        let step = Transition { from: 1, operations: vec![] };
        assert!(chain(1, 2, &[]).unwrap_err().contains("1 -> 2"));
        assert!(chain(1, 2, &[step.clone(), step.clone()]).is_err());
        assert!(chain(1, 1, std::slice::from_ref(&step)).is_err());
        assert!(chain(1, 3, std::slice::from_ref(&step)).unwrap_err().contains("2 -> 3"));
        assert!(chain(1, 2, &[step]).is_ok());
    }
}
