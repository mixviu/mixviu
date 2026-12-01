// SPDX-License-Identifier: MIT OR Apache-2.0
//! Add-only interpretation transitions. A new revision must declare every step.
#[derive(Clone, Debug)]
pub enum Operation {
    Add {
        map: &'static str,
        role: &'static str,
    },
}
#[derive(Clone, Debug)]
pub struct Transition {
    pub from: u32,
    pub operations: Vec<Operation>,
}
pub fn declared() -> Vec<Transition> {
    vec![
        Transition {
            from: 1,
            operations: vec![Operation::Add {
                map: "non_text",
                role: "window_border",
            }],
        },
        Transition {
            from: 2,
            operations: vec![Operation::Add {
                map: "pairs",
                role: "content",
            }],
        },
    ]
}
/// Constructed only by `chain`; references keep the validated table immutable.
#[derive(Debug)]
pub struct ValidatedChain<'a> {
    steps: Vec<&'a Transition>,
}
impl ValidatedChain<'_> {
    pub fn iter(&self) -> impl Iterator<Item = &Transition> {
        self.steps.iter().copied()
    }
}
/// Validate the complete table, including steps outside the requested interval.
pub fn chain(from: u32, to: u32, table: &[Transition]) -> Result<ValidatedChain<'_>, String> {
    if from == 0 || from > to {
        return Err(format!(
            "interpretation revision {from} cannot open under {to}"
        ));
    }
    let mut paths = std::collections::BTreeSet::new();
    for step in table {
        if step.from == 0 || step.from >= to {
            return Err(format!(
                "design transition {} exceeds interpretation revision {to}",
                step.from
            ));
        }
        for Operation::Add { map, role } in &step.operations {
            if !matches!(*map, "non_text" | "pairs")
                || role.is_empty()
                || !role
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || !paths.insert((*map, *role))
            {
                return Err(format!("invalid or repeated Add design.{map}.{role}"));
            }
        }
    }
    for revision in 1..to {
        if table.iter().filter(|step| step.from == revision).count() != 1 {
            return Err(format!(
                "design transition {revision} -> {} missing or duplicated",
                revision + 1
            ));
        }
    }
    Ok(ValidatedChain {
        steps: (from..to)
            .map(|revision| table.iter().find(|step| step.from == revision).unwrap())
            .collect(),
    })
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
        let step = Transition {
            from: 1,
            operations: vec![],
        };
        assert!(chain(1, 2, &[]).unwrap_err().contains("1 -> 2"));
        assert!(chain(1, 2, &[step.clone(), step.clone()]).is_err());
        assert!(chain(1, 1, std::slice::from_ref(&step)).is_err());
        assert!(
            chain(1, 3, std::slice::from_ref(&step))
                .unwrap_err()
                .contains("2 -> 3")
        );
        assert!(chain(1, 2, &[step]).is_ok());
    }
    #[test]
    fn invalid_maps_repeated_paths_and_max_revision_refuse() {
        let add = |map| Operation::Add {
            map,
            role: "window_border",
        };
        for operations in [vec![add("invalid")], vec![add("pairs"), add("pairs")]] {
            assert!(
                chain(
                    1,
                    2,
                    &[Transition {
                        from: 1,
                        operations
                    }]
                )
                .is_err()
            );
        }
        assert!(
            chain(
                1,
                u32::MAX,
                &[Transition {
                    from: u32::MAX,
                    operations: vec![]
                }]
            )
            .is_err()
        );
        assert!(chain(1, u32::MAX, &[]).is_err());
    }
}
