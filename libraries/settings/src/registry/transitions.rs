// SPDX-License-Identifier: MIT OR Apache-2.0
//! Append-only registry data migrations. Historical resolver support must be
//! retained for removed names until their sealed interpretations can be checked.
use super::Values;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Policy {
    Adopt,
    Pin,
}
#[derive(Clone, Debug)]
pub struct DefaultChange {
    pub key: &'static str,
    pub old: Value,
    pub new: Value,
    pub policy: Policy,
}
#[derive(Clone, Debug)]
pub struct Remap {
    /// Remaps use exact serde_json::Value equality (including number representation).
    pub key: &'static str,
    pub old: Value,
    pub new: Value,
}
#[derive(Clone, Debug)]
pub struct Transition {
    pub from: u32,
    pub defaults: Vec<DefaultChange>,
    pub remaps: Vec<Remap>,
    pub retired: Vec<&'static str>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub from: u32,
    pub to: u32,
    pub code: &'static str,
    pub key: String,
    pub old: Value,
    pub new: Value,
}
pub fn declared() -> Vec<Transition> {
    vec![
        Transition {
            from: 2,
            defaults: vec![DefaultChange {
                key: "window.decorations",
                old: "auto".into(),
                new: "csd".into(),
                policy: Policy::Adopt,
            }],
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 3,
            defaults: ["shell.panels.top.pages", "shell.panels.bottom.pages"]
                .into_iter()
                .map(|key| DefaultChange {
                    key,
                    old: Value::Null,
                    new: serde_json::json!([]),
                    policy: Policy::Adopt,
                })
                .collect(),
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 4,
            defaults: [
                ("shell.panels.left.enabled", serde_json::json!(false)),
                ("shell.panels.left.edge", serde_json::json!("left")),
                ("shell.panels.left.mode", serde_json::json!("dock")),
                ("shell.panels.left.autohide", serde_json::json!(false)),
                ("shell.panels.left.output", serde_json::json!("all")),
                ("shell.panels.left.gap", serde_json::json!(false)),
                ("shell.panels.left.extend", serde_json::json!(true)),
                ("shell.panels.left.appearance", serde_json::json!("match")),
                ("shell.panels.left.opacity", serde_json::json!(1.0)),
                ("shell.panels.left.pages", serde_json::json!([])),
                ("shell.panels.left.width_pct", serde_json::json!(23)),
                ("shell.panels.right.enabled", serde_json::json!(false)),
                ("shell.panels.right.edge", serde_json::json!("right")),
                ("shell.panels.right.mode", serde_json::json!("dock")),
                ("shell.panels.right.autohide", serde_json::json!(false)),
                ("shell.panels.right.output", serde_json::json!("all")),
                ("shell.panels.right.gap", serde_json::json!(false)),
                ("shell.panels.right.extend", serde_json::json!(true)),
                ("shell.panels.right.appearance", serde_json::json!("match")),
                ("shell.panels.right.opacity", serde_json::json!(1.0)),
                ("shell.panels.right.pages", serde_json::json!([])),
                ("shell.panels.right.width_pct", serde_json::json!(23)),
            ]
            .into_iter()
            .map(|(key, new)| DefaultChange {
                key,
                old: Value::Null,
                new,
                policy: Policy::Adopt,
            })
            .collect(),
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 5,
            defaults: vec![DefaultChange {
                key: "appearance.mono_size",
                old: Value::Null,
                new: serde_json::json!(design::text_pane::profile().size),
                policy: Policy::Adopt,
            }],
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 6,
            defaults: vec![DefaultChange {
                key: "appearance.scheme",
                old: "mixos".into(),
                new: "mono".into(),
                policy: Policy::Adopt,
            }],
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 7,
            defaults: [
                ("window.gaps", serde_json::json!(0)),
                ("shell.panels.bottom.gap", serde_json::json!(false)),
                ("shell.panels.left.gap", serde_json::json!(false)),
                ("shell.panels.right.gap", serde_json::json!(false)),
            ]
            .into_iter()
            .map(|(key, old)| DefaultChange {
                key,
                old,
                new: Value::Null,
                policy: Policy::Adopt,
            })
            .collect(),
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 8,
            defaults: vec![DefaultChange {
                key: "wallpaper.slideshow.source",
                old: Value::Null,
                new: "folder".into(),
                policy: Policy::Adopt,
            }],
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 9,
            defaults: ["window.snap.edge_px", "window.snap.window_px"]
                .into_iter()
                .map(|key| DefaultChange {
                    key,
                    old: Value::Null,
                    new: 10.into(),
                    policy: Policy::Adopt,
                })
                .collect(),
            remaps: vec![],
            retired: vec![],
        },
        // 10 -> 11 introduces the import bookkeeping family. Existing
        // profiles have no records to rewrite. The format-4 reverse drops it.
        Transition {
            from: 10,
            defaults: vec![],
            remaps: vec![],
            retired: vec![],
        },
        // 11 -> 12 reserves edge modes. Absence still means the scene
        // default. The panel records stay untouched until cutover.
        Transition {
            from: 11,
            defaults: vec![],
            remaps: vec![],
            retired: vec![],
        },
        // No Scout exists until its first complete definition is written.
        Transition {
            from: 12,
            defaults: vec![],
            remaps: vec![],
            retired: vec![],
        },
        Transition {
            from: 13,
            defaults: vec![],
            remaps: vec![],
            retired: vec![],
        },
    ]
}
/// Require every intervening version, exactly once and in order.
pub fn chain(from: u32, to: u32, table: &[Transition]) -> Result<Vec<&Transition>, String> {
    if from < 2 || from > to {
        return Err(format!("registry {from} cannot open under registry {to}"));
    }
    (from..to)
        .map(|v| {
            let matches: Vec<_> = table.iter().filter(|t| t.from == v).collect();
            if matches.len() == 1 {
                Ok(matches[0])
            } else {
                Err(format!(
                    "registry transition {v} -> {} missing or duplicated",
                    v + 1
                ))
            }
        })
        .collect()
}
/// Fill old defaults only where the stored map was absent. Reverse order
/// handles multiple changes to the same key across skipped versions.
pub fn historical(values: &Values, steps: &[&Transition]) -> Values {
    let mut result = values.clone();
    for step in steps.iter().rev() {
        for change in &step.defaults {
            if !values.contains_key(change.key) {
                result.insert(change.key.into(), change.old.clone());
            }
        }
    }
    result
}
pub fn apply(values: &mut Values, steps: &[&Transition]) -> Vec<Entry> {
    let mut report = Vec::new();
    let mut defaults = Values::new();
    for step in steps {
        for change in &step.defaults {
            defaults
                .entry(change.key.into())
                .or_insert_with(|| change.old.clone());
        }
    }
    for step in steps {
        let mut record = |code, key: &str, old, new| {
            report.push(Entry {
                from: step.from,
                to: step.from + 1,
                code,
                key: key.into(),
                old,
                new,
            })
        };
        if step.from == 13 {
            design::size_names::migrate(values, "tune.style.", |old, new, value, chosen| {
                let code = if value == chosen {
                    "size_renamed"
                } else {
                    "size_conflict"
                };
                record(code, old, value.clone(), serde_json::json!({(new): chosen}));
            });
        }
        if step.from == 6 {
            let before = values.clone();
            super::theming::migrate(values);
            for key in before
                .keys()
                .chain(values.keys())
                .collect::<std::collections::BTreeSet<_>>()
            {
                if before.get(key) != values.get(key) {
                    record(
                        "theming_v1",
                        key,
                        before.get(key).cloned().unwrap_or(Value::Null),
                        values.get(key).cloned().unwrap_or(Value::Null),
                    );
                }
            }
        }
        if step.from == 13 {
            for (key, value) in values.iter_mut() {
                let Some(name) = key.strip_prefix("tune.style.") else {
                    continue;
                };
                let Some(entry) = super::tunable(&format!("style.{name}")) else {
                    continue;
                };
                if let (Some(design::TunableRange::Number { min, max, .. }), Some(n)) =
                    (&entry.range, value.as_f64())
                {
                    let bounded = n.clamp(*min, *max);
                    if entry.kind == "radius" && (value.as_u64().is_none() || bounded != n) {
                        let next = Value::from(bounded.round() as u64);
                        record("size_rounded", key, value.clone(), next.clone());
                        *value = next;
                    } else if bounded != n {
                        record("size_bounded", key, value.clone(), bounded.into());
                        *value = bounded.into();
                    }
                }
            }
        }
        if step.from == 5
            && let Some((old, new)) = crate::migrate::shared_mono_size(values)
        {
            record("shared_mono_size", "appearance.mono_size", old, new);
        }
        if step.from == 8
            && !values.contains_key("wallpaper.slideshow.source")
            && values
                .get("wallpaper.slideshow.images")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        {
            // Before the source was stored, a populated list took precedence.
            let key = "wallpaper.slideshow.source";
            let source = Value::from("items");
            values.insert(key.into(), source.clone());
            record("slideshow_source", key, Value::Null, source);
        }
        for change in &step.defaults {
            // Sources are immutable inputs, never migration destinations.
            debug_assert_ne!(change.old, change.new, "no-op default transition");
            if change.key == "appearance.source" {
                continue;
            }
            // Registry 8 makes yesterday's explicit default values Auto too.
            if step.from == 7 && values.get(change.key) == Some(&change.old) {
                values.remove(change.key);
            }
            defaults.insert(change.key.into(), change.new.clone());
            if !values.contains_key(change.key) {
                if change.policy == Policy::Pin {
                    values.insert(change.key.into(), change.old.clone());
                }
                record(
                    if change.policy == Policy::Pin {
                        "pinned"
                    } else {
                        "adopted"
                    },
                    change.key,
                    change.old.clone(),
                    change.new.clone(),
                );
            }
        }
        for remap in &step.remaps {
            if remap.key != "appearance.source" && values.get(remap.key) == Some(&remap.old) {
                values.insert(remap.key.into(), remap.new.clone());
                record(
                    crate::migrate::REPLACED,
                    remap.key,
                    remap.old.clone(),
                    remap.new.clone(),
                );
            }
        }
        for key in &step.retired {
            if *key != "appearance.source"
                && let Some(old) = values.remove(*key)
            {
                record(crate::migrate::RETIRED, key, old, Value::Null);
            }
        }
        values.retain(|key, value| {
            let default = defaults
                .get(key)
                .cloned()
                .or_else(|| super::lookup(key).ok()?.default_value());
            if key != "appearance.source" && default.as_ref() == Some(value) {
                record("sparsified", key, value.clone(), Value::Null);
                false
            } else {
                true
            }
        });
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slideshow_migration_preserves_list_precedence_and_both_sources() {
        let table = declared();
        let steps = chain(8, 9, &table).unwrap();
        let mut values = Values::from([
            ("wallpaper.slideshow.enabled".into(), true.into()),
            ("wallpaper.slideshow.folder".into(), "/srv/walls".into()),
        ]);
        apply(&mut values, &steps);
        assert!(!values.contains_key("wallpaper.slideshow.source"));
        let items = serde_json::json!(["/srv/slide.avif"]);
        values.insert("wallpaper.slideshow.images".into(), items.clone());
        apply(&mut values, &steps);
        assert_eq!(values["wallpaper.slideshow.source"], "items");
        assert_eq!(values["wallpaper.slideshow.folder"], "/srv/walls");
        assert_eq!(values["wallpaper.slideshow.images"], items);
        assert!(super::super::apply(&values, &Values::new(), &[]).is_ok());
    }

    #[test]
    fn gaps_migrate_old_defaults_to_auto_and_keep_nondefaults() {
        let table = declared();
        let steps = chain(7, 8, &table).unwrap();
        let mut values = Values::from([
            ("window.gaps".into(), serde_json::json!(0)),
            ("shell.panels.bottom.gap".into(), serde_json::json!(false)),
            ("shell.panels.left.gap".into(), serde_json::json!(true)),
            ("shell.panels.top.gap".into(), serde_json::json!(true)),
        ]);
        let old = historical(&Values::new(), &steps);
        assert_eq!(old["window.gaps"], serde_json::json!(0));
        assert_eq!(old["shell.panels.right.gap"], serde_json::json!(false));
        apply(&mut values, &steps);
        assert!(!values.contains_key("window.gaps"));
        assert!(!values.contains_key("shell.panels.bottom.gap"));
        assert_eq!(values["shell.panels.left.gap"], serde_json::json!(true));
        assert_eq!(values["shell.panels.top.gap"], serde_json::json!(true));
        values.insert("window.gaps".into(), serde_json::json!(12));
        apply(&mut values, &steps);
        assert_eq!(values["window.gaps"], serde_json::json!(12));
    }
    #[test]
    fn terminal_size_moves_once_and_an_authored_shared_size_wins() {
        let table = declared();
        let steps = chain(5, 6, &table).unwrap();
        for size in [16.67, 16.666666666666668] {
            let mut values = Values::from([("terminal.font.size".into(), serde_json::json!(size))]);
            let old = historical(&values, &steps);
            assert_eq!(old["terminal.font.size"], serde_json::json!(size));
            assert!(old["appearance.mono_size"].is_null());
            let report = apply(&mut values, &steps);
            assert_eq!(values["appearance.mono_size"], serde_json::json!(size));
            assert!(!values.contains_key("terminal.font.size"));
            assert!(report.iter().any(|e| e.code == "shared_mono_size"));
            let saved = values.clone();
            assert!(apply(&mut values, &chain(6, 6, &table).unwrap()).is_empty());
            assert_eq!(values, saved);
        }
        let mut values = Values::from([
            ("terminal.font.size".into(), serde_json::json!(16.67)),
            ("appearance.mono_size".into(), serde_json::json!(18.0)),
        ]);
        apply(&mut values, &steps);
        assert_eq!(values["appearance.mono_size"], serde_json::json!(18.0));
        assert!(!values.contains_key("terminal.font.size"));
    }
    #[test]
    fn pin_same_default_then_pin_and_source_exemption() {
        let make = |from, old: &str, new: &str, policy| Transition {
            from,
            defaults: vec![DefaultChange {
                key: "window.decorations",
                old: old.into(),
                new: new.into(),
                policy,
            }],
            remaps: vec![],
            retired: vec![],
        };
        let table = [
            make(2, "auto", "csd", Policy::Pin),
            make(3, "csd", "auto", Policy::Adopt),
            make(4, "auto", "ssd", Policy::Pin),
        ];
        let mut values = Values::from([("appearance.source".into(), Value::Null)]);
        let mut reports = Vec::new();
        for (step, code) in table.iter().zip(["pinned", "sparsified", "pinned"]) {
            let report = apply(&mut values, &[step]);
            assert_eq!(report.len(), 1);
            assert_eq!(report[0].code, code);
            assert_eq!((report[0].from, report[0].to), (step.from, step.from + 1));
            assert_eq!(
                values
                    .get("window.decorations")
                    .unwrap_or(&step.defaults[0].new),
                "auto"
            );
            assert_eq!(values.get("appearance.source"), Some(&Value::Null));
            reports.extend(report);
        }
        let mut skipped = Values::from([("appearance.source".into(), Value::Null)]);
        let report = apply(&mut skipped, &table.iter().collect::<Vec<_>>());
        assert_eq!(skipped, values);
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            serde_json::to_value(reports).unwrap()
        );
    }
}
