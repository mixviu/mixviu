// SPDX-License-Identifier: MIT OR Apache-2.0
//! Client revision gates using real output, with historical additions removed.
use crate::{
    consumer::Consumer,
    fallback::PresentationKind,
    reducer::{Decision, Reducer},
    *,
};
use std::{cell::Cell, collections::BTreeMap};

thread_local! { pub(super) static CLIENT_REVISION: Cell<Option<u32>> = const { Cell::new(None) }; }
pub(super) fn at_revision<T>(revision: u32, body: impl FnOnce() -> T) -> T {
    struct Reset(Option<u32>);
    impl Drop for Reset {
        fn drop(&mut self) {
            CLIENT_REVISION.with(|v| v.set(self.0));
        }
    }
    let _reset = Reset(CLIENT_REVISION.with(|v| v.replace(Some(revision))));
    body()
}
pub(super) fn project_local(
    mut effective: BTreeMap<String, Effective>,
) -> BTreeMap<String, Effective> {
    if interpretation_revision() < 3 {
        for value in effective.values_mut() {
            value.design.pairs.remove("content");
        }
    }
    if interpretation_revision() < 2 {
        for value in effective.values_mut() {
            value.design.non_text.remove("window_border");
        }
    }
    effective
}
pub(super) fn snapshot(revision: u32) -> Snapshot {
    at_revision(revision, || {
        let values = registry::Values::from([
            ("appearance.scheme".into(), serde_json::json!("forest")),
            ("accessibility.text_scale".into(), serde_json::json!(1.5)),
        ]);
        Snapshot {
            schema: SCHEMA,
            interpretation_revision: revision,
            binding: Binding {
                instance: "example".into(),
                profile: "default".into(),
            },
            incarnation: "authority".into(),
            revision: Revision(1),
            design_revision: Revision(1),
            source_digest: source_digest(EMBEDDED_DEFAULT_SOURCE),
            desktop: migrate::reverse(&values).desktop,
            effective: project_local(
                resolve::values::resolve(&values, EMBEDDED_DEFAULT_SOURCE).unwrap(),
            ),
            values,
        }
    })
}
pub(super) fn consumer() -> Consumer {
    Consumer::for_app(snapshot(1).binding, "ced").unwrap()
}
pub(super) fn install(state: &mut Consumer, snapshot: Snapshot) {
    let subscribe = state.connected(1).unwrap();
    let read = state.complete(&subscribe, Ok(None)).unwrap();
    assert!(state.complete(&read, Ok(Some(snapshot))).is_none());
    assert!(state.acknowledge(&state.pending().unwrap().clone()));
}

#[test]
fn interpretation_wire_roundtrips_and_legacy_absence_is_zero() {
    for original in [snapshot(1), snapshot(2)] {
        assert_eq!(
            original.effective["desktop"]
                .design
                .non_text
                .contains_key("window_border"),
            original.interpretation_revision == 2
        );
        for wire in [
            serde_json::to_value(&original).unwrap(),
            serde_json::to_value(compact::encode(&original).unwrap()).unwrap(),
            serde_json::to_value(compact::encode_values(&original, &original.values).unwrap())
                .unwrap(),
        ] {
            assert_eq!(
                wire["interpretation_revision"],
                original.interpretation_revision
            );
            let decoded = compact::decode(wire.clone()).unwrap();
            assert_eq!(
                decoded.interpretation_revision,
                original.interpretation_revision
            );
            assert_eq!(decoded.effective, original.effective);
            let mut legacy = wire;
            legacy
                .as_object_mut()
                .unwrap()
                .remove("interpretation_revision");
            assert_eq!(compact::decode(legacy).unwrap().interpretation_revision, 0);
        }
    }
}

#[test]
fn interpretation_mismatches_keep_last_good_or_local_fallback_without_read_loops() {
    // A real revision-2 compiler output confronts a revision-1 client; a
    // revision-2 client also refuses genuine revision-1 output. No identity rewrite.
    for (client_revision, incoming) in [
        (1, snapshot(2)),
        (2, snapshot(1)),
        (1, {
            let mut s = snapshot(1);
            s.interpretation_revision = 0;
            s
        }),
        (1, {
            let mut wire = serde_json::to_value(snapshot(1)).unwrap();
            wire.as_object_mut()
                .unwrap()
                .remove("interpretation_revision");
            compact::decode(wire).unwrap()
        }),
    ] {
        at_revision(client_revision, || {
            for last_good in [false, true] {
                let mut state = consumer();
                let good = snapshot(client_revision);
                if last_good {
                    install(&mut state, good.clone());
                } else {
                    let request = state.fallback_request().unwrap();
                    let prepared = request.prepare(None, |_, _, _| Ok(())).unwrap();
                    assert_eq!(prepared.kind(), PresentationKind::Embedded);
                    assert!(state.complete_fallback(&request, Ok(prepared)));
                    assert!(state.acknowledge(&state.pending().unwrap().clone()));
                    let subscribe = state.connected(1).unwrap();
                    let read = state.complete(&subscribe, Ok(None)).unwrap();
                    assert!(state.complete(&read, Ok(Some(incoming.clone()))).is_none());
                }
                let before = state.applied().unwrap().clone();
                let read = state.refresh().unwrap();
                assert!(state.complete(&read, Ok(Some(incoming.clone()))).is_none());
                for _ in 0..3 {
                    assert!(state.observe(1, incoming.clone()).is_none());
                }
                if let Some(update) = state.pending().cloned() {
                    state.acknowledge(&update);
                }
                assert!(
                    state.applied() == Some(&before),
                    "revision mismatch changed last good presentation"
                );
                assert_eq!(state.fault().unwrap().code, "unsupported_interpretation");
                assert!(state.pending().is_none());
                assert!(state.current_work().is_none());
                assert!(state.retry_deadline().is_none());
                assert!(state.retry().is_none());
                assert_eq!(
                    state.presentation_kind(),
                    Some(if last_good {
                        PresentationKind::LastGood
                    } else {
                        PresentationKind::Embedded
                    })
                );
                #[cfg(feature = "cache")]
                if let Some(save) = state.cache_save() {
                    assert_eq!(save.identity().revision, before.revision);
                }
                let mut reducer = Reducer::new(good.binding.clone());
                assert_eq!(reducer.install(good.clone(), true, 0), Decision::Install);
                assert_eq!(
                    reducer.install(incoming.clone(), true, 0),
                    Decision::Unsupported
                );
                assert_eq!(reducer.current(), Some(&good));
            }
        });
    }
    assert_eq!(interpretation_revision(), design::INTERPRETATION_REVISION);
}

#[cfg(feature = "native")]
#[test]
fn interpretation_native_delivery_refuses_revision_without_scheduling_recovery() {
    at_revision(1, || {
        let mut state = consumer();
        let good = snapshot(1);
        install(&mut state, good.clone());
        for revision in [Some(2), Some(0), None] {
            let future = snapshot(2);
            let mut wire =
                serde_json::to_value(compact::encode_values(&future, &future.values).unwrap())
                    .unwrap();
            if let Some(revision) = revision {
                wire["interpretation_revision"] = revision.into();
            } else {
                wire.as_object_mut()
                    .unwrap()
                    .remove("interpretation_revision");
            }
            let command = bus::native_client::IncomingCommand {
                generation: 1,
                from: "noded".into(),
                command: topics::snapshot_topic("default"),
                id: None,
                args: serde_json::Value::Null,
                body: serde_json::to_string(&wire).unwrap(),
                headers: BTreeMap::from([
                    ("topic".into(), topics::snapshot_topic("default")),
                    ("broker_service".into(), "settingsd".into()),
                ]),
            };
            assert!(state.native_delivery(&command).is_none());
            assert_eq!(state.applied(), Some(&good));
            assert!(state.pending().is_none());
            assert!(state.retry_deadline().is_none());
            assert_eq!(state.fault().unwrap().code, "unsupported_interpretation");
        }
    });
}

#[cfg(feature = "cache")]
#[test]
fn interpretation_refused_snapshot_is_never_written_to_cache() {
    at_revision(1, || {
        use std::fs;
        for mut incoming in [snapshot(2), snapshot(1)] {
            if incoming.interpretation_revision == 1 {
                incoming.interpretation_revision = 0;
            }
            let directory = tempfile::tempdir().unwrap();
            let mut state = consumer();
            install(&mut state, snapshot(1));
            let mut writer = cache::Writer::open(directory.path(), &state).unwrap();
            let good = state.cache_save().unwrap();
            writer.write(&good).unwrap();
            let file = directory.path().join(format!(
                "{}.json",
                digest(&(state.binding(), "app:ced", false)).unwrap()
            ));
            let before = fs::read(&file).unwrap();
            // Even an internally captured bad save cannot bypass disk validation.
            let bad = cache::refused_save_for_test(&good, incoming.clone());
            assert!(
                writer.write(&bad).is_err(),
                "refused snapshot reached cache"
            );
            assert_eq!(
                fs::read(&file).unwrap(),
                before,
                "refused snapshot changed cache bytes"
            );
            let read = state.refresh().unwrap();
            state.complete(&read, Ok(Some(incoming)));
            assert!(state.cache_save().unwrap().same_capture(&good));
            assert_eq!(
                cache::load(directory.path(), &state).unwrap().snapshot(),
                state.applied().unwrap()
            );
        }
    });
}
