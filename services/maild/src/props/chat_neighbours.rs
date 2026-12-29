// SPDX-License-Identifier: MIT OR Apache-2.0
//! One local, live routing rule. No node names come from a message body.

use ::props::{
    bus::mutation::PropsRouter,
    hooks::{HookCtx, HookError, HookFuture, HookHandler, Hooks},
    namespace::{
        Cardinality, FieldSchema, FieldType, NamespaceName, NamespaceSpec, PropertySchema,
        StorageBackendKind,
    },
    record::RecordKey,
    runtime::Runtime,
    sqlite::{JsonValuesMapping, SqliteStore},
    store::{PropertyStore, StoreError},
    value::PropValue,
};
use anyhow::{Result, ensure};
use std::{collections::BTreeSet, sync::Arc};
use tokio::sync::{Mutex, watch};

pub const NAME: &str = "chat_neighbours";

#[derive(Default, Clone, PartialEq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Rule {
    pub suffix: String,
    pub chat_group: String,
    pub neighbours: BTreeSet<String>,
    #[serde(skip)]
    pub unreadable: bool,
}

fn label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Rule {
    fn parse(value: &PropValue) -> Result<Self> {
        let rule: Self = serde_json::from_value(serde_json::to_value(value)?)?;
        ensure!(
            rule.suffix.is_empty()
                || (rule.suffix.len() <= 251 && rule.suffix.split('.').all(label)),
            "invalid mail suffix"
        );
        ensure!(
            rule.neighbours.is_empty() || !rule.suffix.is_empty(),
            "neighbours need the mail suffix"
        );
        ensure!(
            rule.chat_group.len() <= 32
                && rule.chat_group.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b == b'-'
                    || b == b'_'),
            "invalid chat group"
        );
        ensure!(
            rule.neighbours.iter().all(|n| label(n)),
            "invalid neighbour"
        );
        Ok(rule)
    }

    pub fn node<'a>(&self, domain: &'a str) -> Option<&'a str> {
        let (node, suffix) = domain.split_once('.')?;
        (label(node) && suffix == self.suffix && !suffix.is_empty()).then_some(node)
    }
}

#[derive(Clone)]
pub(crate) struct Settings(pub watch::Sender<Rule>);

impl Default for Settings {
    fn default() -> Self {
        Self(watch::channel(Rule::default()).0)
    }
}

fn name() -> NamespaceName {
    NamespaceName::new(NAME).unwrap()
}

#[derive(Clone)]
struct Apply {
    store: Arc<SqliteStore>,
    settings: Settings,
    serial: Arc<Mutex<()>>,
}

impl Apply {
    async fn refresh(&self) -> Result<()> {
        let _guard = self.serial.lock().await;
        self.reload().await
    }

    async fn reload(&self) -> Result<()> {
        #[cfg(test)]
        let result = if std::env::var_os("MAILD_TEST_ROOT").is_some_and(|root| {
            std::path::Path::new(&root)
                .join("settings-unreadable")
                .exists()
        }) {
            Err(anyhow::anyhow!("fixture read error"))
        } else {
            self.read_rule().await
        };
        #[cfg(not(test))]
        let result = self.read_rule().await;
        self.settings.0.send_if_modified(|old| {
            let next = result.as_ref().cloned().unwrap_or_else(|_| Rule {
                unreadable: true,
                ..old.clone()
            });
            if *old == next {
                return false;
            }
            *old = next;
            true
        });
        result.map(|_| ())
    }

    async fn read_rule(&self) -> Result<Rule> {
        match self.store.get(&RecordKey::singleton(name())).await {
            Ok(row) => Rule::parse(&row.value.value),
            Err(StoreError::NotFound) => Ok(Rule::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn recover(&self, error: anyhow::Error) {
        tracing::warn!(%error, "chat settings read failed");
        let apply = self.clone();
        tokio::spawn(async move {
            let mut delay = 1;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                let _guard = apply.serial.lock().await;
                let unreadable = apply.settings.0.borrow().unreadable;
                if !unreadable || apply.reload().await.is_ok() {
                    break;
                }
                delay = (delay * 2).min(60);
            }
        });
    }
}

impl HookHandler for Apply {
    fn before_set<'a>(&'a self, ctx: &'a HookCtx) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let value = ctx
                .new
                .as_ref()
                .ok_or_else(|| HookError::validation("missing rule"))?;
            Rule::parse(value).map_err(|e| HookError::validation(e.to_string()))?;
            Ok(())
        })
    }

    fn after_set<'a>(&'a self, _: &'a HookCtx) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if let Err(error) = self.refresh().await {
                self.recover(error);
            }
            Ok(())
        })
    }

    fn after_delete<'a>(&'a self, ctx: &'a HookCtx) -> HookFuture<'a, ()> {
        self.after_set(ctx)
    }
}

pub(crate) async fn register(
    router: &mut PropsRouter,
    store: &Arc<SqliteStore>,
    settings: &Settings,
) -> Result<()> {
    let field = |name: &str, ty, help: &str| FieldSchema {
        name: name.into(),
        ty,
        default: None,
        secret: false,
        help: help.into(),
        since: None,
        until: None,
        validators: Vec::new(),
    };
    let mut spec = NamespaceSpec::new(
        name(),
        PropertySchema::new(vec![
            field(
                "suffix",
                FieldType::String,
                "Mail suffix shared by neighbouring nodes",
            ),
            field(
                "chat_group",
                FieldType::String,
                "Chat group for remote domains under the suffix",
            ),
            field(
                "neighbours",
                FieldType::List {
                    item: Box::new(FieldType::String),
                },
                "Allowed node names",
            ),
        ]),
        Cardinality::Singleton {
            canonical_key: "current".into(),
        },
        StorageBackendKind::SqliteTable {
            table: "__props_values".into(),
        },
    );
    let apply = Apply {
        store: store.clone(),
        settings: settings.clone(),
        serial: Arc::new(Mutex::new(())),
    };
    store.register_namespace(&spec, Arc::new(JsonValuesMapping::new(name())))?;
    if let Err(error) = apply.refresh().await {
        apply.recover(error);
    }
    spec.hooks = Hooks::new(apply);
    router
        .register(Arc::new(Runtime::new(
            router.service(),
            spec,
            store.clone(),
        )))
        .map_err(anyhow::Error::msg)
}
