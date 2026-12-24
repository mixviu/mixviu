// SPDX-License-Identifier: MIT OR Apache-2.0
//! Reuse deterministic point compilations within exhaustive source validation.
use super::compile_point;
use crate::{DesignCompileResult, DesignContext, DesignSourceDocument};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

const MAX_SOURCES: usize = 4;
const MAX_CONTEXTS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SourceKey {
    content: String,
    identity: crate::SourceIdentity,
}

impl SourceKey {
    pub(super) fn new(document: &DesignSourceDocument) -> Self {
        Self {
            content: crate::document_digest(document),
            identity: document.identity.clone(),
        }
    }
}

struct SourceEntry {
    key: SourceKey,
    contexts: BTreeMap<DesignContext, Arc<DesignCompileResult>>,
}

#[derive(Default)]
struct Cache {
    sources: VecDeque<SourceEntry>,
}

impl Cache {
    fn get(&self, key: &SourceKey, context: &DesignContext) -> Option<Arc<DesignCompileResult>> {
        self.sources
            .iter()
            .find(|entry| entry.key == *key)?
            .contexts
            .get(context)
            .cloned()
    }

    fn insert(
        &mut self,
        key: &SourceKey,
        context: DesignContext,
        result: Arc<DesignCompileResult>,
    ) {
        let index = self.sources.iter().position(|entry| entry.key == *key);
        let index = index.unwrap_or_else(|| {
            if self.sources.len() == MAX_SOURCES {
                self.sources.pop_front();
            }
            self.sources.push_back(SourceEntry {
                key: key.clone(),
                contexts: BTreeMap::new(),
            });
            self.sources.len() - 1
        });
        let contexts = &mut self.sources[index].contexts;
        if contexts.len() == MAX_CONTEXTS && !contexts.contains_key(&context) {
            contexts.clear();
        }
        contexts.insert(context, result);
    }
}

// A label is not a content identity: parsed sources can be edited in place.
// document_digest covers all authored fields and distinguishes signed zero,
// unlike PartialEq on a document containing floats. Include the diagnostic
// identity too. Context contains every other compiler input. Nothing here is
// persisted or revision-stamped.
static CACHE: Mutex<Cache> = Mutex::new(Cache {
    sources: VecDeque::new(),
});

pub(super) fn compile(
    key: &SourceKey,
    document: &DesignSourceDocument,
    context: DesignContext,
) -> Arc<DesignCompileResult> {
    if let Some(result) = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key, &context)
    {
        return result;
    }
    // Never hold the cache mutex during compilation. Concurrent misses can
    // duplicate pure work; neither waits behind another source's compile.
    let result = Arc::new(compile_point(document, context.clone()));
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, context, result.clone());
    result
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_key_preserves_signed_zero_and_diagnostic_identity() {
        let mut zero = crate::parse_design_source(
            crate::SourceIdentity::new("cache-key"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        zero.v1
            .primitives
            .metrics
            .insert("cache-key-control".into(), crate::MetricSource::ratio(0.0));
        let mut negative = zero.clone();
        negative
            .v1
            .primitives
            .metrics
            .insert("cache-key-control".into(), crate::MetricSource::ratio(-0.0));
        assert_eq!(zero, negative, "PartialEq alone would lose the sign");
        assert_ne!(SourceKey::new(&zero), SourceKey::new(&negative));
        let mut renamed = zero.clone();
        renamed.identity = crate::SourceIdentity::new("another-label");
        assert_ne!(SourceKey::new(&zero), SourceKey::new(&renamed));
    }

    #[test]
    fn sources_and_contexts_cannot_grow_the_cache_without_bound() {
        let mut cache = Cache::default();
        let result = Arc::new(DesignCompileResult::Fatal(crate::DesignCompileFailure {
            attempted_source: crate::SourceIdentity::new("bound-control"),
            diagnostics: Vec::new(),
        }));
        for source in 0..MAX_SOURCES + 1 {
            let key = SourceKey {
                content: source.to_string(),
                identity: crate::SourceIdentity::new("bound-control"),
            };
            for app in 0..MAX_CONTEXTS * 2 + 1 {
                let context = DesignContext {
                    app: Some(format!("app-{app}")),
                    ..Default::default()
                };
                cache.insert(&key, context.clone(), result.clone());
                assert!(Arc::ptr_eq(&cache.get(&key, &context).unwrap(), &result));
                assert!(cache.sources.len() <= MAX_SOURCES);
                assert!(
                    cache
                        .sources
                        .iter()
                        .all(|entry| entry.contexts.len() <= MAX_CONTEXTS)
                );
            }
        }
        let evicted = SourceKey {
            content: "0".into(),
            identity: crate::SourceIdentity::new("bound-control"),
        };
        let last_context = DesignContext {
            app: Some(format!("app-{}", MAX_CONTEXTS * 2)),
            ..Default::default()
        };
        assert!(cache.get(&evicted, &last_context).is_none());
    }
}
