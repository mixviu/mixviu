// SPDX-License-Identifier: MIT OR Apache-2.0
//! Registry data migration; content and old interpretation verified before writes.
use crate::store::{Accepted, FORMAT, PRIMARY, Store, encode};
use serde_json::{Value, json};
use settings::{
    registry::{self, transitions as t},
    *,
};

/// S6 may rewrite a profile only when the shipped S4 source binds every
/// current colour to the house form. Authored profile sources stay untouched.
pub(crate) fn require_house_form(source: &str) -> anyhow::Result<()> {
    let doc = design::parse_design_source(design::SourceIdentity::new("theming-gate"), source)
        .map_err(|error| anyhow::anyhow!("theming migration pending: {error:?}"))?;
    anyhow::ensure!(
        doc.v1.families.style.as_ref().is_some_and(|family| {
            ["ocean", "crimson", "stone", "forest", "sunset", "mono"]
                .iter()
                .all(|name| family.schemes.get(*name).map(String::as_str) == Some("mixviu"))
        }),
        "theming migration pending: S4 mixviu form is not present"
    );
    Ok(())
}

pub fn plan(record: Accepted, text: &str) -> anyhow::Result<(Accepted, Value)> {
    plan_with(record, text, registry::REGISTRY_VERSION, &t::declared())
}
fn plan_with(
    record: Accepted,
    text: &str,
    target: u32,
    table: &[t::Transition],
) -> anyhow::Result<(Accepted, Value)> {
    plan_with_content(record, text, target, table, false)
}
/// Store open/recovery already verified the original seal before deciding
/// whether corruption permits recovery. Do not hash that input a second time.
/// Precondition: `record` must already have passed its content check.
pub(crate) fn plan_after_content(
    record: Accepted,
    text: &str,
) -> anyhow::Result<(Accepted, Value)> {
    plan_with_content(
        record,
        text,
        registry::REGISTRY_VERSION,
        &t::declared(),
        true,
    )
}
fn plan_with_content(
    mut record: Accepted,
    text: &str,
    target: u32,
    table: &[t::Transition],
    content_verified: bool,
) -> anyhow::Result<(Accepted, Value)> {
    if content_verified {
        record.check_stored_fields()?;
    } else {
        record.check_stored(&record.binding)?;
    }
    let design_table = crate::design_transition::declared();
    let revision = crate::design_transition::revision();
    let interpretation = if record.format == FORMAT {
        record.interpretation_revision
    } else {
        1
    };
    let design_steps = design::transitions::chain(interpretation, revision, &design_table)
        .map_err(anyhow::Error::msg)?;
    let steps = t::chain(record.registry_version, target, table).map_err(anyhow::Error::msg)?;
    if record.registry_version < 7 && target >= 7 {
        require_house_form(settings::EMBEDDED_DEFAULT_SOURCE)?;
    }
    let historical = t::historical(&record.values, &steps);
    let old = if record.registry_version < 7 {
        crate::design_transition::compile_historical(&historical, &record.embedded_source)?
    } else {
        crate::design_transition::compile(&historical, &record.embedded_source)?
    };
    let source = record
        .values
        .get("appearance.source")
        .and_then(Value::as_str)
        .unwrap_or(&record.embedded_source);
    let source_identity = settings::source_digest(source);
    let design_entries = if record.format == FORMAT {
        crate::design_transition::compare(
            &record.effective_map,
            &old,
            &design_steps,
            &source_identity,
        )?
    } else {
        anyhow::ensure!(
            record.effective_digest == settings::digest(&old)?,
            "accepted interpretation changed; declared transitions do not explain it"
        );
        vec![]
    };
    if record.format == FORMAT && record.registry_version == target && interpretation == revision {
        record.interpretation_after_content()?;
        return Ok((record, Value::Null));
    }
    let from = record.registry_version;
    let previous = if record.format == FORMAT {
        record.effective_map.clone()
    } else {
        old.clone()
    };
    let old_seal = record.content_digest.clone();
    let entries = t::apply(&mut record.values, &steps);
    record.format = FORMAT;
    record.registry_version = target;
    record.revision = Revision(
        record
            .revision
            .0
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("revision exhausted"))?,
    );
    let (effective, _) = record.resolve()?;
    if previous != effective {
        record.design_revision = Revision(
            record
                .design_revision
                .0
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("design revision exhausted"))?,
        );
    }
    record.effective_digest = settings::digest(&effective)?;
    let resolution_changed = previous != effective;
    record.interpretation_revision = revision;
    record.effective_map = effective.clone();
    let source_digest = settings::source_digest(text);
    let prefix = if interpretation != revision {
        format!("design-{interpretation}-{revision}-{}", record.revision.0)
    } else {
        format!("registry-{from}-{target}-{}", record.revision.0)
    };
    let operation_id = crate::store::receipt_id(&prefix, &record.receipts);
    // No new-content seal here: it would create a cycle through request_digest.
    let report = json!({"schema":2,"from_registry":from,"to_registry":target,
        "from_interpretation":interpretation,"to_interpretation":revision,
        "source_digest":source_digest,"old_content_digest":old_seal,
        "entries":entries,"design_entries":design_entries,
        "sources":{"embedded_rewritten":false,"appearance_rewritten":false,
            "identity":source_identity,"resolution_changed":resolution_changed}});
    record.receipts.push(Receipt {
        operation_id,
        request_digest: report_digest(&report)?,
        incarnation: record.incarnation.clone(),
        revision: record.revision,
        outcome: Outcome::Changed,
    });
    crate::store::trim_receipts(&mut record.receipts);
    record.seal()?;
    preflight(&record)?;
    encode(&report)?;
    Ok((record, report))
}
pub(crate) fn on_open(store: &Store, record: Accepted, text: &str) -> anyhow::Result<Accepted> {
    let planned = plan_after_content(record.clone(), text)?;
    persist_plan(store, record, text, planned, |_| Ok(()))
}
#[cfg(test)]
pub(crate) fn on_open_with(
    store: &Store,
    record: Accepted,
    text: &str,
    cut: impl FnMut(u8) -> anyhow::Result<()>,
) -> anyhow::Result<Accepted> {
    let planned = plan(record.clone(), text)?;
    persist_plan(store, record, text, planned, cut)
}
fn persist_plan(
    store: &Store,
    record: Accepted,
    text: &str,
    (accepted, report): (Accepted, Value),
    mut cut: impl FnMut(u8) -> anyhow::Result<()>,
) -> anyhow::Result<Accepted> {
    let mut stage = 0;
    let mut written = || {
        stage += 1;
        cut(stage)
    };
    preserve_with(store, &record, text, &report, PRIMARY, &mut written)?;
    store.migrate_backup_with(&record.binding, &mut written)?;
    written()?; // Before primary rename.
    store.replace(PRIMARY, &encode(&accepted)?)?;
    written()?; // After rename/sync, including ambiguous acknowledgement.
    Ok(accepted)
}
pub(crate) fn preflight(record: &Accepted) -> anyhow::Result<()> {
    record.check(&record.binding)?;
    encode(record)?;
    crate::authority::snapshot(record, record.interpretation_after_content()?.0)?;
    Ok(())
}
pub(crate) fn report_digest(report: &impl serde::Serialize) -> anyhow::Result<String> {
    Ok(settings::source_digest(std::str::from_utf8(&encode(
        report,
    )?)?))
}
pub(crate) fn preserve_with(
    store: &Store,
    record: &Accepted,
    text: &str,
    report: &Value,
    name: &str,
    cut: &mut impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let prefix = name.strip_suffix(".conf.mix").expect("profile document");
    // Keep round-6 registry evidence, and independently own the design interval.
    if record.format != FORMAT || record.registry_version != registry::REGISTRY_VERSION {
        preserve_interval_with(
            store,
            format!(
                "{prefix}.format{}.registry{}",
                record.format, record.registry_version
            ),
            registry::REGISTRY_VERSION,
            text,
            report,
            cut,
        )?;
    }
    if record.format == FORMAT
        && record.interpretation_revision != crate::design_transition::revision()
    {
        preserve_interval_with(
            store,
            format!(
                "{prefix}.format{}.registry{}.design{}-{}",
                record.format,
                record.registry_version,
                record.interpretation_revision,
                crate::design_transition::revision()
            ),
            crate::design_transition::revision(),
            text,
            report,
            cut,
        )?;
    }
    Ok(())
}
pub(crate) fn preserve_interval(
    store: &Store,
    stem: String,
    target: u32,
    text: &str,
    report: &Value,
) -> anyhow::Result<()> {
    preserve_interval_with(store, stem, target, text, report, &mut || Ok(()))
}
fn preserve_interval_with(
    store: &Store,
    mut stem: String,
    target: u32,
    text: &str,
    report: &Value,
    cut: &mut impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if store.exists(&format!("{stem}.conf.mix"))?
        && store.read(&format!("{stem}.conf.mix"))? != text.as_bytes()
    {
        stem = format!("{stem}.to{}.{}", target, settings::source_digest(text));
    }
    let report_bytes = encode(report)?;
    let mut report_name = format!("{stem}.migration.mx");
    if store.exists(&report_name)? && store.read(&report_name)? != report_bytes {
        report_name = format!(
            "{stem}.report-{}.migration.mx",
            settings::source_digest(std::str::from_utf8(&report_bytes)?)
        );
    }
    for (name, bytes) in [
        (format!("{stem}.conf.mix"), text.as_bytes().to_vec()),
        (report_name, report_bytes),
    ] {
        anyhow::ensure!(
            !store.exists(&name)? || store.read(&name)? == bytes,
            "kept migration evidence differs: {name}"
        );
        store.keep(&name, &bytes)?;
        cut()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn theming_old_profile_loads_keeps_source_and_record_and_reopens_unchanged() {
        use settings::registry::theming;
        for scheme in [
            "ocean", "crimson", "stone", "forest", "sunset", "mono", "adwaita", "breeze", "pro",
            "studio", "classic", "mix",
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut record = old(registry::Values::new());
            record.format = FORMAT;
            record.registry_version = 6;
            record.interpretation_revision = 1;
            record.values = registry::Values::from([
                ("appearance.scheme".into(), json!(scheme)),
                ("apps.example.scheme".into(), json!(scheme)),
                ("appearance.style".into(), json!("adwaita")),
                ("appearance.accent".into(), json!("#3584e4")),
                (
                    "appearance.accent_palette".into(),
                    json!(vec!["#000000"; 9]),
                ),
                ("appearance.window_bg".into(), json!("#202020")),
                ("appearance.container_bg".into(), json!("#303030")),
                ("appearance.control_tint".into(), json!("#405060")),
                ("appearance.text_tint".into(), json!("#ffffff")),
                ("appearance.frosted.thickness".into(), json!(10)),
                ("appearance.frosted.opacity".into(), json!(0.75)),
                ("appearance.frosted.panel".into(), json!(true)),
                ("appearance.frosted.applets".into(), json!(true)),
                ("appearance.frosted.system".into(), json!(true)),
                ("appearance.frosted.windows".into(), json!(true)),
                (
                    "appearance.source".into(),
                    json!(format!(
                        "# pinned source stays byte-identical\n{}\n",
                        include_str!(
                            "../tests/fixtures/2026-12-11-before-610-scroll.theme.conf.mix"
                        )
                    )),
                ),
            ]);
            record.effective_map = record.resolve().unwrap().0;
            record.effective_digest = settings::digest(&record.effective_map).unwrap();
            record.seal().unwrap();
            let original = String::from_utf8(encode(&record).unwrap()).unwrap();
            crate::store::create_directory(root.path()).unwrap();
            std::fs::write(root.path().join(PRIMARY), &original).unwrap();
            let (store, migrated) = Store::open(root.path(), &record.binding).unwrap();
            assert_eq!(migrated.registry_version, registry::REGISTRY_VERSION);
            assert!(
                theming::REMOVED
                    .iter()
                    .all(|key| !migrated.values.contains_key(*key))
            );
            assert_eq!(
                registry::effective(&migrated.values, "appearance.scheme").unwrap(),
                theming::scheme(scheme)
            );
            assert_eq!(
                migrated.values["apps.example.scheme"],
                theming::scheme(scheme)
            );
            assert_eq!(
                migrated.values["appearance.source"],
                record.values["appearance.source"]
            );
            assert_eq!(
                store.read("desktop.format6.registry6.conf.mix").unwrap(),
                original.as_bytes()
            );
            let once = store.read(PRIMARY).unwrap();
            drop(store);
            let (store, reopened) = Store::open(root.path(), &record.binding).unwrap();
            assert_eq!(store.read(PRIMARY).unwrap(), once);
            assert_eq!(reopened.revision, migrated.revision);
        }
    }

    #[test]
    fn theming_preserves_layout_and_surface_with_current_geometry() {
        use settings::view::{Look, View};
        let before = registry::Values::from([("appearance.scheme".into(), json!("adwaita"))]);
        let mut after = before.clone();
        registry::theming::migrate(&mut after);
        let render = |source: &str, scheme, style, mode| {
            let doc =
                design::parse_design_source(design::SourceIdentity::new("gate"), source).unwrap();
            let design::DesignCompileResult::Success(result) = design::compile_design_context(
                &doc,
                design::DesignContext {
                    scheme,
                    style,
                    mode,
                    ..Default::default()
                },
            ) else {
                panic!("form must compile")
            };
            result.candidate.dictionary().clone()
        };
        let look = Look::of(&after);
        for mode in design::Mode::ALL {
            let mut old = render(
                include_str!("../tests/fixtures/2026-12-11-before-610-scroll.theme.conf.mix"),
                design::Scheme::Adwaita,
                None,
                mode,
            );
            let tokens = old.style.as_mut().unwrap();
            tokens.scroll_bars = design::family::style::ScrollBars::Solid;
            tokens.scroll_allocated = 6.0;
            tokens.scroll_width = 2.0;
            tokens.scroll_width_hot = 6.0;
            tokens.scroll_handle_min = 16.0;
            tokens.scroll_margin = 0.0;
            tokens.scroll_handle_alpha_rest = 0.12;
            tokens.scroll_handle_alpha_hot = 0.22;
            tokens.scroll_handle_alpha_active = 0.28;
            tokens.scroll_track_alpha_rest = 0.03;
            tokens.scroll_track_alpha_hot = 0.06;
            tokens.scroll_track_alpha_active = 0.08;
            tokens.menu_separator_height = 9.2;
            // Shared Plasma metrics replacing the historical per-widget sizes.
            tokens.control_radius = 5;
            tokens.text_caption = 11.5;
            tokens.text_small = 12.0;
            tokens.text_label = 13.0;
            tokens.text_title = 14.0;
            tokens.text_heading = 18.0;
            tokens.row = 30.0;
            tokens.control = 32.0;
            tokens.pane_header = 44.0;
            tokens.tool_margin = 9.0;
            tokens.button_icon_share = 0.5;
            tokens.space_md = 8.0;
            tokens.space_sm = 4.0;
            tokens.space_snug = 6.0;
            tokens.space_roomy = 12.0;
            tokens.control_small = 24.0;
            tokens.icon_tiny = 12.0;
            tokens.icon_minor = 14.0;
            tokens.icon_small = 16.0;
            tokens.pane_footer = 30.0;
            tokens.menu_highlight_radius = 0;
            // The frozen source predates the new shared controls and rails.
            tokens.checkbox_box = 16.0;
            tokens.toggle_box_radius = 3.0;
            tokens.rail = 50.0;
            tokens.rail_button = 36.0;
            tokens.switch_track_w = 32.0;
            tokens.switch_track_h = 16.0;
            tokens.toggle_knob = 6.0;
            tokens.toggle_knob_inset = 8.0;
            tokens.toggle_tick = 1.5;
            tokens.slider_knob_studio = 6.0;
            tokens.slider_width = 128.0;
            tokens.value_width = 72.0;
            // Account for the authored Craft dialog and document tab defaults.
            tokens.tabs_pro_close = 16.0;
            tokens.tabs_pro_close_from_right = 20.0;
            tokens.tabs_pro_pad = 44.0;
            tokens.tabs_studio_close_from_right = 20.0;
            let new = render(
                settings::EMBEDDED_DEFAULT_SOURCE,
                design::Scheme::Mono,
                look.appearance
                    .style
                    .as_deref()
                    .and_then(design::Style::from_name),
                mode,
            );
            let mut old_tokens = old.style.unwrap().values();
            let mut new_tokens = new.style.unwrap().values();
            for token in [
                "scroll_bars",
                "scroll_handle_alpha_rest",
                "scroll_handle_alpha_hot",
                "scroll_handle_alpha_active",
                "scroll_track_alpha_rest",
                "scroll_track_alpha_hot",
                "scroll_track_alpha_active",
            ] {
                old_tokens.remove(token);
                new_tokens.remove(token);
            }
            assert_eq!(
                new_tokens, old_tokens,
                "the migration must preserve layout outside the approved geometry changes"
            );
            // The renderers use the shared surface, rather than the raw
            // authored chrome colour (which they replace during painting).
            assert_eq!(
                design::surface::shared(&new.colours, mode).1.to_srgba8(),
                design::surface::shared(&old.colours, mode).1.to_srgba8(),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn theming_gate_accepts_s4_and_stays_pending_without_its_form() {
        require_house_form(settings::EMBEDDED_DEFAULT_SOURCE).unwrap();
        let without_s4 = settings::EMBEDDED_DEFAULT_SOURCE.replace("mixviu", "plain");
        let error = require_house_form(&without_s4).unwrap_err().to_string();
        assert!(error.contains("pending") && error.contains("S4"), "{error}");
    }
    use super::*;
    use crate::store::{BACKUP, Stored};
    use std::path::Path;

    #[test]
    fn registry_eleven_keeps_preferences_and_design_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let values = registry::Values::from([
            ("shell.panels.bottom.mode".into(), json!("overlay")),
            ("shell.panels.bottom.autohide".into(), json!(true)),
            ("shell.panels.top.mode".into(), json!("overlay")),
            ("ced.editor.light".into(), json!(true)),
        ]);
        let mut record = Accepted::initial(old(registry::Values::new()).binding, values).unwrap();
        record.registry_version = 11;
        record.seal().unwrap();
        let table = t::declared();
        let steps = t::chain(11, 12, &table).unwrap();
        assert_eq!(t::historical(&record.values, &steps), record.values);
        let original = encode(&record).unwrap();
        crate::store::create_directory(dir.path()).unwrap();
        std::fs::write(dir.path().join(PRIMARY), &original).unwrap();

        let (store, next) = Store::open(dir.path(), &record.binding).unwrap();
        assert_eq!(next.registry_version, registry::REGISTRY_VERSION);
        assert_eq!(next.values, record.values);
        assert_eq!(next.design_revision, record.design_revision);
        assert_eq!(next.effective_map, record.effective_map);
        assert_eq!(next.embedded_source, record.embedded_source);
        assert_eq!(next.incarnation, record.incarnation);
        assert_eq!(
            store.read("desktop.format6.registry11.conf.mix").unwrap(),
            original
        );
    }

    #[test]
    fn registry_seven_gap_defaults_become_auto_once_on_open() {
        use settings::view::{Panels, View, Window};
        for explicit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut record = Accepted::initial(
                old(registry::Values::new()).binding,
                registry::Values::new(),
            )
            .unwrap();
            record.registry_version = 7;
            record
                .values
                .insert("appearance.density".into(), json!("spacious"));
            if explicit {
                record.values.insert("window.gaps".into(), json!(0));
                for side in ["bottom", "left", "right"] {
                    record
                        .values
                        .insert(format!("shell.panels.{side}.gap"), json!(false));
                }
            }
            record.effective_map = record.resolve().unwrap().0;
            record.effective_digest = settings::digest(&record.effective_map).unwrap();
            record.seal().unwrap();
            crate::store::create_directory(dir.path()).unwrap();
            std::fs::write(dir.path().join(PRIMARY), encode(&record).unwrap()).unwrap();
            let (store, next) = Store::open(dir.path(), &record.binding).unwrap();
            assert_eq!(next.registry_version, registry::REGISTRY_VERSION);
            assert!(!next.values.contains_key("window.gaps"));
            assert_eq!(Window::of(&next.values).gaps, 8);
            let panels = Panels::of(&next.values);
            for panel in [panels.bottom, panels.left, panels.right] {
                assert!(!panel.gap);
            }
            let bytes = std::fs::read(dir.path().join(PRIMARY)).unwrap();
            drop(store);
            let (_store, reopened) = Store::open(dir.path(), &record.binding).unwrap();
            assert_eq!(reopened.revision, next.revision);
            assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), bytes);
        }
    }

    #[test]
    fn registry_five_moves_terminal_size_to_shared_size_and_reopens_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = Accepted::initial(
            old(registry::Values::new()).binding,
            registry::Values::from([("terminal.font.size".into(), json!(16.67))]),
        )
        .unwrap();
        record.registry_version = 5;
        record.effective_map = record.resolve().unwrap().0;
        record.effective_digest = settings::digest(&record.effective_map).unwrap();
        record.seal().unwrap();
        crate::store::create_directory(dir.path()).unwrap();
        std::fs::write(dir.path().join(PRIMARY), encode(&record).unwrap()).unwrap();
        let (store, next) = Store::open(dir.path(), &record.binding).unwrap();
        assert_eq!(next.registry_version, registry::REGISTRY_VERSION);
        assert_eq!(next.values["appearance.mono_size"], json!(16.67));
        assert!(!next.values.contains_key("terminal.font.size"));
        assert_eq!(next.effective_map, next.effective().unwrap());
        assert_eq!(
            next.receipts.last().unwrap().operation_id,
            format!("registry-5-{}-2", registry::REGISTRY_VERSION)
        );
        let bytes = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        drop(store);
        let (_store, reopened) = Store::open(dir.path(), &record.binding).unwrap();
        assert_eq!(reopened.revision, next.revision);
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), bytes);
    }

    fn old(values: registry::Values) -> Accepted {
        let mut record = Accepted::initial(
            Binding {
                profile: "example".into(),
                instance: "example".into(),
            },
            registry::Values::new(),
        )
        .unwrap();
        record.format = 5;
        record.registry_version = 2;
        record.interpretation_revision = 0;
        // A pre-S6 record is authored against its pre-S8 dictionaries.
        record.embedded_source =
            include_str!("../tests/fixtures/2026-12-11-before-610-scroll.theme.conf.mix").into();
        record.effective_map.clear();
        record.values = values;
        record.effective_digest = settings::digest(&record.resolve().unwrap().0).unwrap();
        record.seal().unwrap();
        record
    }
    fn text(record: &Accepted) -> String {
        // Format 5 never wrote a registry_version field.
        let mut value = serde_json::to_value(record).unwrap();
        for field in [
            "registry_version",
            "interpretation_revision",
            "effective_map",
        ] {
            value.as_object_mut().unwrap().remove(field);
        }
        String::from_utf8(encode(&value).unwrap()).unwrap()
    }
    fn install(root: &Path, record: &Accepted) -> String {
        crate::store::create_directory(root).unwrap();
        let text = text(record);
        std::fs::write(root.join(PRIMARY), &text).unwrap();
        text
    }
    fn files(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    }
    #[test]
    fn refused_backup_interpretation_does_not_block_a_verified_primary() {
        // Exercise both on_open's migration route and an already-current primary.
        for migrate_primary in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut primary = old(registry::Values::new());
            let mut backup = primary.clone();
            backup
                .values
                .insert("window.decorations".into(), "ssd".into());
            backup.seal().unwrap();
            backup.check(&backup.binding).unwrap();
            let refused = text(&backup);
            assert!(
                plan(backup.clone(), &refused)
                    .unwrap_err()
                    .to_string()
                    .contains("do not explain")
            );
            if !migrate_primary {
                primary = plan(primary.clone(), &text(&primary)).unwrap().0;
            }
            let primary_text = String::from_utf8(encode(&primary).unwrap()).unwrap();
            let expected = if migrate_primary {
                plan(primary.clone(), &primary_text).unwrap().0
            } else {
                primary.clone()
            };
            std::fs::write(dir.path().join(PRIMARY), &primary_text).unwrap();
            std::fs::write(dir.path().join(BACKUP), &refused).unwrap();
            let (store, served) = Store::open(dir.path(), &primary.binding).unwrap();
            assert_eq!(served.content_digest, expected.content_digest);
            assert_eq!(served.effective().unwrap(), expected.effective().unwrap());
            assert!(!store.restored);
            let stem = format!(
                "desktop.previous.refused-{}",
                settings::source_digest(&refused)
            );
            assert_eq!(
                store.read(&format!("{stem}.conf.mix")).unwrap(),
                refused.as_bytes()
            );
            let report: Value =
                strict::from_str(&store.read_text(&format!("{stem}.migration.mx")).unwrap())
                    .unwrap();
            assert_eq!(report["status"], "refused");
            assert_eq!(report["backup"], BACKUP);
            assert!(report["error"].as_str().unwrap().contains("do not explain"));
            assert_eq!(store.read(BACKUP).unwrap(), refused.as_bytes());
            drop(store);
            let before = files(dir.path());
            drop(Store::open(dir.path(), &primary.binding).unwrap());
            assert_eq!(files(dir.path()), before, "repeated refusal is idempotent");
        }
    }
    #[test]
    fn every_registry_write_cut_resumes_without_losing_evidence() {
        let primary = old(registry::Values::from([(
            "appearance.mode".into(),
            "light".into(),
        )]));
        let mut backup = primary.clone();
        backup.values.clear();
        backup.effective_digest = digest(&backup.resolve().unwrap().0).unwrap();
        backup.seal().unwrap();
        let primary_text = text(&primary);
        let backup_text = text(&backup);
        let expected = plan(primary.clone(), &primary_text).unwrap().0;
        // Two primary sidecars, two backup sidecars, before/after backup
        // replacement, and before/after primary replacement: eight hooks.
        for stop in 1..=8 {
            let dir = tempfile::tempdir().unwrap();
            install(dir.path(), &primary);
            std::fs::write(dir.path().join(BACKUP), &backup_text).unwrap();
            let store = Store::lock(dir.path(), false).unwrap();
            let mut stages = Vec::new();
            let result = on_open_with(&store, primary.clone(), &primary_text, |stage| {
                stages.push(stage);
                if stage == stop {
                    anyhow::bail!("injected registry cut {stage}")
                }
                Ok(())
            });
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("injected registry cut")
            );
            assert_eq!(stages, (1..=stop).collect::<Vec<_>>());
            let interrupted = files(dir.path());
            assert!(interrupted.contains_key(PRIMARY), "cut {stop} lost primary");
            drop(store);
            let (store, served) = Store::open(dir.path(), &primary.binding).unwrap();
            assert_eq!(served.content_digest, expected.content_digest, "cut {stop}");
            assert_eq!(served.values, expected.values);
            assert!(!store.restored, "valid primary must never roll back");
            for (prefix, bytes) in [
                ("desktop", &primary_text),
                ("desktop.previous", &backup_text),
            ] {
                assert_eq!(
                    store
                        .read(&format!("{prefix}.format5.registry2.conf.mix"))
                        .unwrap(),
                    bytes.as_bytes(),
                    "cut {stop}"
                );
                let report: Value = strict::from_str(
                    &store
                        .read_text(&format!("{prefix}.format5.registry2.migration.mx"))
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(report["source_digest"], settings::source_digest(bytes));
            }
            // Evidence already durable at the cut is never changed by resume.
            for (name, bytes) in interrupted
                .iter()
                .filter(|(name, _)| name.contains("registry2"))
            {
                assert_eq!(&store.read(name).unwrap(), bytes, "cut {stop}: {name}");
            }
            drop(store);
            let done = files(dir.path());
            drop(Store::open(dir.path(), &primary.binding).unwrap());
            assert_eq!(files(dir.path()), done);
        }
    }
    #[test]
    fn absent_effective_retired_key_requires_future_registry_support() {
        let record =
            Accepted::initial(old(registry::Values::new()).binding, Default::default()).unwrap();
        assert!(!record.values.contains_key("appearance.mode"));
        let effective = record.effective().unwrap();
        assert!(!effective.is_empty());
        assert!(effective.values().all(|context| !context.mode.is_empty()));
        let mut table = t::declared();
        table.push(t::Transition {
            from: registry::REGISTRY_VERSION,
            defaults: vec![],
            remaps: vec![],
            retired: vec!["appearance.mode"],
        });
        let steps = t::chain(
            registry::REGISTRY_VERSION,
            registry::REGISTRY_VERSION + 1,
            &table,
        )
        .unwrap();
        let mut values = record.values.clone();
        let entries = t::apply(&mut values, &steps);
        assert_eq!(values, record.values);
        assert!(
            entries.is_empty(),
            "absence is not an authored value to retire"
        );
        // This binary still compiles the key into its effective map. Do not
        // pretend a data-only retirement implements a future resolver removal.
        // The first real retirement must supply historical resolver support.
        assert!(
            plan_with(
                record.clone(),
                &String::from_utf8(encode(&record).unwrap()).unwrap(),
                registry::REGISTRY_VERSION + 1,
                &table
            )
            .is_err()
        );
    }
    #[test]
    fn registry_three_adopts_empty_page_declarations_without_rewriting_values() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = Accepted::initial(
            old(registry::Values::new()).binding,
            registry::Values::new(),
        )
        .unwrap();
        record.registry_version = 3;
        record.effective_map = record.resolve().unwrap().0;
        record.effective_digest = settings::digest(&record.effective_map).unwrap();
        record.seal().unwrap();
        crate::store::create_directory(dir.path()).unwrap();
        let before = encode(&record).unwrap();
        std::fs::write(dir.path().join(PRIMARY), &before).unwrap();
        let (_store, next) = Store::open(dir.path(), &record.binding).unwrap();
        assert_eq!(next.values, record.values);
        assert_eq!(next.registry_version, registry::REGISTRY_VERSION);
        assert_eq!(
            next.receipts.last().unwrap().operation_id,
            format!("registry-3-{}-2", registry::REGISTRY_VERSION)
        );
        let report: Value = strict::from_str(
            &std::fs::read_to_string(dir.path().join("desktop.format6.registry3.migration.mx"))
                .unwrap(),
        )
        .unwrap();
        for panel in ["top", "bottom"] {
            let key = format!("shell.panels.{panel}.pages");
            assert_eq!(registry::effective(&next.values, &key), Some(json!([])));
            assert!(
                report["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["key"] == key
                        && e["code"] == "adopted"
                        && e["old"].is_null()
                        && e["new"] == json!([]))
            );
        }
    }

    #[test]
    fn registry_four_adopts_side_records_without_rewriting_authored_values() {
        let dir = tempfile::tempdir().unwrap();
        let values = registry::Values::from([("shell.panels.bottom.opacity".into(), json!(0.7))]);
        let mut record = Accepted::initial(old(registry::Values::new()).binding, values).unwrap();
        record.registry_version = 4;
        record.effective_map = record.resolve().unwrap().0;
        record.effective_digest = settings::digest(&record.effective_map).unwrap();
        record.seal().unwrap();
        crate::store::create_directory(dir.path()).unwrap();
        std::fs::write(dir.path().join(PRIMARY), encode(&record).unwrap()).unwrap();
        let (_store, next) = Store::open(dir.path(), &record.binding).unwrap();
        assert_eq!(next.values, record.values);
        assert_eq!(next.interpretation_revision, 1);
        assert_eq!(next.registry_version, registry::REGISTRY_VERSION);
        assert_eq!(
            next.receipts.last().unwrap().operation_id,
            format!("registry-4-{}-2", registry::REGISTRY_VERSION)
        );
        let report: Value = strict::from_str(
            &std::fs::read_to_string(dir.path().join("desktop.format6.registry4.migration.mx"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            next.receipts.last().unwrap().request_digest,
            report_digest(&report).unwrap()
        );
        for side in ["left", "right"] {
            let key = format!("shell.panels.{side}.width_pct");
            assert_eq!(registry::effective(&next.values, &key), Some(json!(23)));
            assert!(
                report["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["key"] == key
                        && e["code"] == "adopted"
                        && e["old"].is_null()
                        // Strict-data reports decode numbers as f64.
                        && e["new"].as_f64() == Some(23.0))
            );
        }
    }

    #[test]
    fn adopt_keep_reseal_and_restore_format5_reader() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        let before = install(dir.path(), &record);
        let preview = crate::migration::dry_run(dir.path(), &record.binding, None).unwrap();
        assert_eq!(preview["status"], "would_migrate");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap(),
            before
        );
        let (store, next) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(store.migrated);
        assert_eq!(
            crate::migration::dry_run(dir.path(), &record.binding, None).unwrap()["status"],
            "current"
        );
        assert_eq!(
            (next.format, next.registry_version),
            (6, registry::REGISTRY_VERSION)
        );
        assert_eq!(
            next.interpretation_revision,
            design::INTERPRETATION_REVISION
        );
        assert_eq!(next.effective_map, next.effective().unwrap());
        assert!(!next.values.contains_key("window.decorations"));
        assert_eq!(
            registry::effective(&next.values, "window.decorations"),
            Some("csd".into())
        );
        next.check(&record.binding).unwrap();
        next.effective().unwrap();
        let kept = "desktop.format5.registry2.conf.mix";
        assert_eq!(
            std::fs::read_to_string(dir.path().join(kept)).unwrap(),
            before
        );
        let report: Value = strict::from_str(
            &std::fs::read_to_string(dir.path().join("desktop.format5.registry2.migration.mx"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(report["entries"][0]["code"], "adopted");
        drop(store);
        std::fs::copy(dir.path().join(kept), dir.path().join(PRIMARY)).unwrap();
        let Stored::Current(restored) =
            Stored::parse(&std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap()).unwrap()
        else {
            panic!("format 5 reader");
        };
        assert_eq!(restored.format, 5);
        assert_eq!(restored.content_digest, record.content_digest);
        restored.check(&record.binding).unwrap(); // original format-5 digest tuple
        restored.effective().unwrap(); // original registry-2 interpretation
        assert!(!dir.path().join(BACKUP).exists());
    }
    #[test]
    fn format6_seals_map_and_interpretation_revision() {
        let record = Accepted::initial(
            old(registry::Values::new()).binding,
            registry::Values::new(),
        )
        .unwrap();
        assert_eq!(
            record.interpretation_revision,
            design::INTERPRETATION_REVISION
        );
        assert_eq!(record.effective_map, record.effective().unwrap());
        let roundtrip =
            Stored::parse(&String::from_utf8(encode(&record).unwrap()).unwrap()).unwrap();
        roundtrip.check(&record.binding).unwrap();
        let mut altered = record.clone();
        altered
            .effective_map
            .values_mut()
            .next()
            .unwrap()
            .decorations = "ssd".into();
        assert!(
            altered
                .check(&record.binding)
                .unwrap_err()
                .to_string()
                .contains("content digest")
        );
        altered.seal().unwrap(); // The map also has its own effective digest.
        assert!(
            altered
                .check(&record.binding)
                .unwrap_err()
                .to_string()
                .contains("effective map digest")
        );
        assert!(altered.effective().is_err());
        let mut cache = crate::mirror::Cache::of(&record, "example").unwrap();
        cache.effective_map.clear();
        cache.seal().unwrap();
        assert!(cache.check(&record.binding, "example").is_err());
        let mut changed = record.clone();
        changed.interpretation_revision += 1;
        assert!(
            changed
                .check(&record.binding)
                .unwrap_err()
                .to_string()
                .contains("content digest")
        );
        changed.seal().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PRIMARY), encode(&changed).unwrap()).unwrap();
        std::fs::write(dir.path().join(BACKUP), encode(&record).unwrap()).unwrap();
        let before = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        let error = Store::open(dir.path(), &record.binding)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("interpretation revision 2") && error.contains("newer than supported")
        );
        assert!(!error.contains("migration required"));
        assert!(!dir.path().join(crate::store::LOCK).exists());
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), before);
        for error in [
            changed.check(&record.binding).unwrap_err(),
            changed.effective().unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(
                message.contains("interpretation revision 2")
                    && message.contains("current interpretation revision 1"),
                "{message}"
            );
        }
    }
    #[test]
    fn explicit_auto_and_pin() {
        let explicit = old(registry::Values::from([(
            "window.decorations".into(),
            "auto".into(),
        )]));
        let (next, report) = plan(explicit.clone(), &text(&explicit)).unwrap();
        assert_eq!(next.values["window.decorations"], "auto");
        assert!(
            !report["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["key"] == "window.decorations")
        );
        let absent = old(registry::Values::new());
        let mut table = t::declared();
        table[0].defaults[0].policy = t::Policy::Pin;
        let (next, report) = plan_with(
            absent.clone(),
            &text(&absent),
            registry::REGISTRY_VERSION,
            &table,
        )
        .unwrap();
        assert_eq!(next.values["window.decorations"], "auto");
        assert_eq!(report["entries"][0]["code"], "pinned");
        assert_eq!(next.resolve().unwrap().0["desktop"].decorations, "auto");
        assert_eq!(next.resolve().unwrap().0["desktop"].scheme, "mono");
        assert!(next.design_revision > absent.design_revision);
    }
    #[test]
    fn format5_mirror_is_kept_and_rebuilt_as_a_cache_miss() {
        let record = old(registry::Values::new());
        record.effective().unwrap();
        let mut cache = crate::mirror::Cache::of(&record, "example").unwrap();
        cache.format = 5;
        // Exact format-5 mirror content tuple and fields, as shipped.
        cache.content_digest = settings::digest(&(
            (
                cache.schema,
                &cache.binding,
                &cache.authority,
                &cache.incarnation,
                cache.revision,
                cache.design_revision,
                &cache.values,
                &cache.embedded_source,
                &cache.effective_digest,
            ),
            5_u32,
        ))
        .unwrap();
        let mut legacy = serde_json::to_value(&cache).unwrap();
        for field in [
            "registry_version",
            "interpretation_revision",
            "effective_map",
        ] {
            legacy.as_object_mut().unwrap().remove(field);
        }
        let bytes = encode(&legacy).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(crate::mirror::CACHE), &bytes).unwrap();
        let current = Accepted::initial(record.binding.clone(), registry::Values::new()).unwrap();
        let fresh = crate::mirror::Cache::of(&current, "example").unwrap();
        let (rebuilt, origin) =
            crate::mirror::open(dir.path(), &record.binding, "example", || Ok(fresh.clone()))
                .unwrap();
        assert_eq!(rebuilt, fresh);
        let crate::mirror::Origin::Rebuilt {
            refused: Some(kept),
        } = origin
        else {
            panic!("cache miss")
        };
        assert_eq!(std::fs::read(dir.path().join(kept)).unwrap(), bytes);
        let (_, origin) = crate::mirror::open(dir.path(), &record.binding, "example", || {
            panic!("fresh cache must open")
        })
        .unwrap();
        assert_eq!(origin, crate::mirror::Origin::Cached);
    }
    #[test]
    fn explicit_csd_opens_from_disk_as_primary_or_backup() {
        for backup in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let record = old(registry::Values::from([(
                "window.decorations".into(),
                "csd".into(),
            )]));
            let before = install(dir.path(), &record);
            let Stored::Current(parsed) = Stored::parse(&before).unwrap() else {
                panic!("legacy")
            };
            assert_eq!(parsed.values["window.decorations"], "csd");
            parsed.check(&record.binding).unwrap();
            parsed.effective().unwrap();
            if backup {
                std::fs::write(dir.path().join(BACKUP), &before).unwrap();
                std::fs::write(dir.path().join(PRIMARY), "{").unwrap();
            }
            let (store, accepted) = Store::open(dir.path(), &record.binding).unwrap();
            assert!(store.migrated);
            assert_eq!(store.restored, backup);
            assert_eq!(
                (accepted.format, accepted.registry_version),
                (FORMAT, registry::REGISTRY_VERSION)
            );
            assert!(!accepted.values.contains_key("window.decorations"));
            assert_eq!(accepted.effective().unwrap()["desktop"].decorations, "csd");
            let reopened =
                Stored::parse(&std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap()).unwrap();
            reopened.check(&record.binding).unwrap();
            reopened.servable("").unwrap();
            let prefix = if backup {
                "desktop.previous"
            } else {
                "desktop"
            };
            assert_eq!(
                std::fs::read_to_string(
                    dir.path()
                        .join(format!("{prefix}.format5.registry2.conf.mix"))
                )
                .unwrap(),
                before
            );
            let report: Value = strict::from_str(
                &std::fs::read_to_string(
                    dir.path()
                        .join(format!("{prefix}.format5.registry2.migration.mx")),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(report["entries"][0]["code"], "sparsified");
            assert_eq!(report["entries"][0]["old"], "csd");
        }
    }
    #[test]
    fn migrated_backup_recovers_and_writes_without_replacing_original_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        let before = install(dir.path(), &record);
        let backup = old(registry::Values::from([(
            "window.decorations".into(),
            "csd".into(),
        )]));
        std::fs::write(dir.path().join(BACKUP), text(&backup)).unwrap();
        let (store, accepted) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(store.migrated);
        let backup_text = std::fs::read_to_string(dir.path().join(BACKUP)).unwrap();
        let Stored::Current(migrated) = Stored::parse(&backup_text).unwrap() else {
            panic!("backup")
        };
        assert_eq!(
            (migrated.format, migrated.registry_version),
            (FORMAT, registry::REGISTRY_VERSION)
        );
        migrated.check(&record.binding).unwrap();
        migrated.effective().unwrap();
        drop(store);
        std::fs::write(dir.path().join(PRIMARY), "{").unwrap();
        let (mut store, restored) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(store.restored);
        assert_eq!(restored.format, FORMAT);
        let mut next = restored.clone();
        next.revision = Revision(restored.revision.0 + 1);
        next.seal().unwrap();
        store.commit(&restored, &next).unwrap();
        drop(store);
        let (store, reopened) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(!store.migrated);
        assert_eq!(reopened.format, FORMAT);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("desktop.format5.registry2.conf.mix")).unwrap(),
            before
        );
        // A different later migration input cannot replace the first rollback.
        drop(store);
        let later = old(registry::Values::from([(
            "window.decorations".into(),
            "ssd".into(),
        )]));
        let later_text = install(dir.path(), &later);
        let (_store, _) = Store::open(dir.path(), &later.binding).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("desktop.format5.registry2.conf.mix")).unwrap(),
            before
        );
        let interval = format!(
            "desktop.format5.registry2.to{}.{}.conf.mix",
            registry::REGISTRY_VERSION,
            settings::source_digest(&later_text)
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(interval)).unwrap(),
            later_text
        );
        assert_ne!(accepted.content_digest, reopened.content_digest);
    }
    #[test]
    fn recovery_keeps_the_verified_format4_backup_before_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let binding = old(registry::Values::new()).binding;
        let record = crate::format4::Record::initial(binding.clone(), Desktop::default()).unwrap();
        let before = encode(&record).unwrap();
        std::fs::write(dir.path().join(PRIMARY), "{").unwrap();
        std::fs::write(dir.path().join(BACKUP), &before).unwrap();
        let (store, accepted) = Store::open(dir.path(), &binding).unwrap();
        assert!(store.restored && store.migrated);
        assert_eq!(accepted.format, FORMAT);
        accepted.check(&binding).unwrap();
        accepted.effective().unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("desktop.previous.format4.conf.mix")).unwrap(),
            before
        );
        let backup =
            Stored::parse(&std::fs::read_to_string(dir.path().join(BACKUP)).unwrap()).unwrap();
        assert_eq!(backup.format(), FORMAT);
        backup.check(&binding).unwrap();
    }
    #[test]
    fn legacy_serialization_and_write_boundary_cannot_emit_hybrid_records() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        let encoded: Value =
            strict::from_str(&String::from_utf8(encode(&record).unwrap()).unwrap()).unwrap();
        for field in [
            "registry_version",
            "interpretation_revision",
            "effective_map",
        ] {
            assert!(encoded.get(field).is_none());
        }
        let Stored::Current(parsed) =
            Stored::parse(&String::from_utf8(encode(&record).unwrap()).unwrap()).unwrap()
        else {
            panic!("legacy")
        };
        assert_eq!(parsed.content_digest, record.content_digest);
        parsed.check(&record.binding).unwrap();
        let (mut store, current) =
            Store::create(dir.path(), record.binding.clone(), registry::Values::new()).unwrap();
        let before = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        assert!(store.commit(&record, &current).is_err());
        assert!(store.commit(&current, &record).is_err());
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), before);
        assert!(!dir.path().join(BACKUP).exists());
    }
    #[test]
    fn explicit_csd_is_verified_then_sparsified() {
        let record = old(registry::Values::from([(
            "window.decorations".into(),
            "csd".into(),
        )]));
        record.check(&record.binding).unwrap();
        record.effective().unwrap();
        let (next, report) = plan(record.clone(), &text(&record)).unwrap();
        assert!(!next.values.contains_key("window.decorations"));
        assert_eq!(next.effective().unwrap()["desktop"].decorations, "csd");
        assert_eq!(next.effective().unwrap()["desktop"].scheme, "mono");
        assert!(next.design_revision > record.design_revision);
        assert_eq!(
            report["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["key"] == "window.decorations")
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                json!({"from":2,"to":3,"code":"sparsified","key":"window.decorations","old":"csd","new":null})
            ]
        );
    }
    #[test]
    fn a_user_receipt_cannot_collide_with_the_migration_receipt() {
        let mut record = old(registry::Values::new());
        let id = format!("registry-2-{}-2", registry::REGISTRY_VERSION);
        record.receipts.push(Receipt {
            operation_id: id.clone(),
            request_digest: "a".repeat(64),
            incarnation: record.incarnation.clone(),
            revision: record.revision,
            outcome: Outcome::Changed,
        });
        record.seal().unwrap();
        let (next, _) = plan(record.clone(), &text(&record)).unwrap();
        assert_eq!(next.receipts.len(), 2);
        assert_eq!(next.receipts[0].operation_id, id);
        assert_eq!(next.receipts[1].operation_id, format!("{id}-1"));
        next.check(&record.binding).unwrap();
    }
    #[test]
    fn rebinding_format5_preserves_its_original_shape_and_seal() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        install(dir.path(), &record);
        let mut to = record.binding.clone();
        to.instance = "renamed".into();
        Store::rebind(dir.path(), &record.binding, to.clone()).unwrap();
        let text = std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap();
        let value: Value = strict::from_str(&text).unwrap();
        assert!(value.get("registry_version").is_none());
        let restored = Stored::parse(&text).unwrap();
        restored.check(&to).unwrap();
        let Stored::Current(restored) = restored else {
            panic!("format 5")
        };
        assert_eq!(restored.format, 5);
        restored.effective().unwrap();
    }
    #[test]
    fn corruption_and_missing_transition_refused() {
        let mut record = old(registry::Values::new());
        assert!(plan_with(record.clone(), &text(&record), 3, &[]).is_err());
        record
            .values
            .insert("window.decorations".into(), "ssd".into());
        assert!(
            plan(record.clone(), &text(&record))
                .unwrap_err()
                .to_string()
                .contains("content digest")
        );
        record.seal().unwrap(); // content-valid, unexplained effective mismatch
        assert!(
            plan(record.clone(), &text(&record))
                .unwrap_err()
                .to_string()
                .contains("do not explain")
        );
        let dir = tempfile::tempdir().unwrap();
        install(dir.path(), &record);
        assert!(Store::open(dir.path(), &record.binding).is_err());
    }
    #[test]
    fn custom_and_embedded_sources_are_pinned_and_reported() {
        let record = old(registry::Values::from([(
            "appearance.source".into(),
            settings::EMBEDDED_DEFAULT_SOURCE.into(),
        )]));
        let (next, report) = plan(record.clone(), &text(&record)).unwrap();
        assert_eq!(next.embedded_source, record.embedded_source);
        assert_eq!(
            next.values["appearance.source"],
            record.values["appearance.source"]
        );
        assert_eq!(report["sources"]["embedded_rewritten"], false);
        assert_eq!(report["sources"]["appearance_rewritten"], false);
        assert_eq!(
            report["sources"]["resolution_changed"],
            record.effective_digest != next.effective_digest
        );
        println!("REGISTRY_RECEIPT={report}");
    }
    #[test]
    fn newer_registry_is_fenced_before_restore() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = Accepted::initial(
            old(registry::Values::new()).binding,
            registry::Values::new(),
        )
        .unwrap();
        record.registry_version = registry::REGISTRY_VERSION + 1;
        record.seal().unwrap();
        let backup = old(registry::Values::new());
        backup.check(&record.binding).unwrap();
        backup.effective().unwrap();
        let backup_text = text(&backup);
        std::fs::write(dir.path().join(BACKUP), &backup_text).unwrap();
        std::fs::write(dir.path().join(PRIMARY), encode(&record).unwrap()).unwrap();
        let before = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        let error = Store::open(dir.path(), &record.binding)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains(&format!("registry {}", registry::REGISTRY_VERSION + 1))
                && error.contains(&format!("registry {}", registry::REGISTRY_VERSION)),
            "{error}"
        );
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(BACKUP)).unwrap(),
            backup_text
        );
    }
    #[test]
    fn two_steps_remap_retire_and_sources_untouched() {
        let mut table = t::declared();
        table.push(t::Transition {
            from: registry::REGISTRY_VERSION,
            defaults: vec![],
            remaps: vec![t::Remap {
                key: "window.decorations",
                old: "auto".into(),
                new: "ssd".into(),
            }],
            retired: vec!["apps.example.scheme"],
        });
        let record = old(registry::Values::from([
            ("window.decorations".into(), "auto".into()),
            ("apps.example.scheme".into(), "breeze".into()),
        ]));
        // A future registry cannot pass publication preflight. Exercise its
        // data steps independently rather than pretending this binary serves it.
        assert!(
            plan_with(
                record.clone(),
                &text(&record),
                registry::REGISTRY_VERSION + 1,
                &table
            )
            .is_err()
        );
        let steps = t::chain(2, registry::REGISTRY_VERSION + 1, &table).unwrap();
        let mut values = record.values.clone();
        let entries = t::apply(&mut values, &steps);
        assert_eq!(values["window.decorations"], "ssd");
        assert!(!values.contains_key("apps.example.scheme"));
        assert_eq!(entries[entries.len() - 2].code, settings::migrate::REPLACED);
        assert_eq!(entries[entries.len() - 1].code, settings::migrate::RETIRED);
        assert_eq!(
            values.get("appearance.source"),
            record.values.get("appearance.source")
        );
    }
}
