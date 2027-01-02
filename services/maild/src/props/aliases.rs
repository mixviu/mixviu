// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Local aliases in `maild.aliases`. Targets are real accounts, so resolution
//! is single-hop and cannot forward off-site. Legacy `target` stores the first
//! target; `targets` optionally carries the full fan-out list. Delivery always
//! checks real mailboxes before exact aliases and domain catch-alls. Catch-alls
//! never grant a sender identity. Keys and targets fold ASCII case without
//! normalising Unicode. Writes use the Simple property lifecycle and CAS.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ::props::bus::mutation::PropsRouter;
use ::props::hooks::{HookCtx, HookError, HookFuture, HookHandler, Hooks};
use ::props::namespace::{
    Cardinality, FieldSchema, FieldType, NamespaceLifecycle, NamespaceName, NamespaceSpec,
    PropertySchema, StorageBackendKind,
};
use ::props::record::RecordKey;
use ::props::runtime::Runtime;
use ::props::sqlite::{JsonValuesMapping, SqliteStore};
use ::props::store::{PropertyStore, StoreError};
use ::props::value::PropValue;
use anyhow::Result;

use crate::vtoken::VtokenStore;

/// Unqualified namespace name; fully qualified is `maild.aliases`.
pub const NAMESPACE: &str = "aliases";

pub fn namespace_name() -> NamespaceName {
    NamespaceName::new(NAMESPACE).expect("constant namespace name is valid")
}

/// Canonical address form — the single rule applied to the key, the
/// stored `target`, and every resolve/compare. ASCII-lowercase + trim;
/// byte-exact (no Unicode normalization, consistent with the rest of
/// maild's address handling).
pub fn canon(addr: &str) -> String {
    addr.trim().to_ascii_lowercase()
}

/// the props contract schema. `address` is the primary-key body field (the runtime
/// enforces `value.address == wire-key`).
pub fn schema() -> PropertySchema {
    PropertySchema::new(vec![
        FieldSchema {
            name: "address".into(),
            ty: FieldType::String,
            default: None,
            secret: false,
            help: "The alias address (primary key, canonical lowercase)".into(),
            since: None,
            until: None,
            validators: Vec::new(),
        },
        FieldSchema {
            name: "target".into(),
            ty: FieldType::Email,
            default: None,
            secret: false,
            help: "Local account email the alias delivers to / submits as".into(),
            since: None,
            until: None,
            validators: Vec::new(),
        },
        FieldSchema {
            name: "targets".into(),
            ty: FieldType::List {
                item: Box::new(FieldType::Email),
            },
            default: Some(PropValue::List(Vec::new())),
            secret: false,
            help: "Local delivery targets; empty preserves the legacy target field".into(),
            since: None,
            until: None,
            validators: Vec::new(),
        },
        FieldSchema {
            name: "enabled".into(),
            ty: FieldType::Bool,
            default: Some(PropValue::Bool(true)),
            secret: false,
            help: "Whether the alias is active (disabled rows resolve to nothing)".into(),
            since: None,
            until: None,
            validators: Vec::new(),
        },
    ])
}

pub fn spec(hooks: Hooks) -> NamespaceSpec {
    let mut s = NamespaceSpec::new(
        namespace_name(),
        schema(),
        Cardinality::Collection {
            primary_key_field: "address".into(),
        },
        StorageBackendKind::SqliteTable {
            table: "__props_values".into(),
        },
    );
    s.lifecycle = NamespaceLifecycle::Simple;
    s.hooks = hooks;
    s
}

/// Hook handler. `before_set` validates address/target shape, the
/// canonical-form contract, self-alias, and the **account/alias
/// disjointness**: an alias KEY must not be a real account (no shadowing)
/// and the TARGET must BE a real account.
///
/// That disjointness also **subsumes any no-chaining check**: every alias
/// key is a non-account and every target is an account, and the
/// reciprocal guard in `props::accounts` keeps accounts out of the
/// alias-key set — so a target (account) is never an alias key, hence no
/// alias can point at another alias. Resolution is single-hop regardless.
///
/// `accounts_runtime` is a direct `Arc` (accounts registers BEFORE
/// aliases, so it exists at construction) — the same shape
/// `account_overrides` uses to read `accounts`.
pub struct AliasesHooks {
    accounts_runtime: Arc<Runtime>,
    vtokens: Arc<VtokenStore>,
}

impl AliasesHooks {
    pub fn new(accounts_runtime: Arc<Runtime>, vtokens: Arc<VtokenStore>) -> Self {
        Self {
            accounts_runtime,
            vtokens,
        }
    }

    /// True if `email` (canonical) has a live `maild.accounts` row.
    async fn account_exists(&self, email: &str) -> Result<bool, HookError> {
        for email in crate::smtp::envelope::mailbox_addresses(email) {
            let key = RecordKey::collection(crate::props::accounts::namespace_name(), email);
            match self.accounts_runtime.store().get(&key).await {
                Ok(_) => return Ok(true),
                Err(::props::store::StoreError::NotFound) => {}
                Err(e) => {
                    return Err(HookError::hook(format!(
                        "aliases->accounts cross-namespace read failed: {e}"
                    )));
                }
            }
        }
        Ok(false)
    }

    fn validate_email_shape(field: &str, s: &str) -> Result<(), HookError> {
        if s.is_empty() {
            return Err(HookError::validation(format!("{field} is empty")));
        }
        if s.chars().any(char::is_whitespace) {
            return Err(HookError::validation(format!(
                "{field} contains whitespace"
            )));
        }
        let mut parts = s.split('@');
        let local = parts.next().unwrap_or("");
        let domain = parts.next().unwrap_or("");
        if parts.next().is_some() {
            return Err(HookError::validation(format!(
                "{field} has multiple @ separators"
            )));
        }
        if local.is_empty() || domain.is_empty() {
            return Err(HookError::validation(format!(
                "{field} must have non-empty local and domain parts"
            )));
        }
        if !domain.contains('.') {
            return Err(HookError::validation(format!(
                "{field} domain must contain a dot"
            )));
        }
        Ok(())
    }
}

impl HookHandler for AliasesHooks {
    fn before_set<'a>(&'a self, ctx: &'a HookCtx) -> HookFuture<'a, ()> {
        Box::pin(async move {
            // Wire key shape + canonical-form contract: the key IS the
            // alias address and must already be canonical so the stored
            // form matches every `resolve_alias(canon(addr))` lookup.
            if let Some(domain) = ctx.key.key.strip_prefix('@') {
                Self::validate_email_shape("catch-all domain", &format!("catchall@{domain}"))?;
            } else {
                Self::validate_email_shape("alias address", &ctx.key.key)?;
            }
            if ctx.key.key != canon(&ctx.key.key) {
                return Err(HookError::validation(format!(
                    "alias address {:?} is not canonical (expected lowercase/trimmed {:?})",
                    ctx.key.key,
                    canon(&ctx.key.key)
                )));
            }

            // Target shape + canonical form. Read from `new` (Replace) or
            // the merged-with-old view is unnecessary here because both
            // address and target are required fields with no schema
            // default, so a valid create/replace always carries `target`.
            let Some(new) = &ctx.new else {
                // A delete (new = None) needs no body validation.
                return Ok(());
            };
            if ctx.old.is_none() {
                super::refuse_issued_token(&self.vtokens, &ctx.key.key).await?;
            }
            let obj = new
                .as_object()
                .ok_or_else(|| HookError::validation("aliases record must be an object"))?;
            let target = match obj.get("target") {
                Some(PropValue::String(s)) => s.clone(),
                Some(other) => {
                    return Err(HookError::validation(format!(
                        "target must be a string email (got {})",
                        other.type_name()
                    )));
                }
                None => return Err(HookError::validation("target is required")),
            };
            let targets =
                targets_from_value(new).map_err(|e| HookError::validation(e.to_string()))?;
            if targets.first() != Some(&target) {
                return Err(HookError::validation(
                    "target must equal the first targets entry",
                ));
            }
            let mut unique = std::collections::BTreeSet::new();
            for target in targets {
                Self::validate_email_shape("target", &target)?;
                if target != canon(&target) {
                    return Err(HookError::validation(format!(
                        "target {target:?} is not canonical (expected {:?})",
                        canon(&target)
                    )));
                }

                // Self-alias: a row that points to itself is a no-op loop.
                if ctx.key.key == target {
                    return Err(HookError::validation(
                        "alias address and target are identical (self-alias)",
                    ));
                }

                // Account/alias disjointness. Without these an alias could
                // SHADOW a real account — `mc@` could be both a live account
                // and an alias `mc@ → eve@`, so the resolve-before-lookup
                // paths would deliver mc@'s mail to eve@ AND let eve@ submit
                // `From: mc@`. So:
                //   * the alias KEY must NOT be a real account (no shadowing);
                //   * the TARGET MUST be a real account (the contract — mail
                //     to the alias has somewhere live to land).
                // (The reciprocal "an account email must not be an alias key"
                // is enforced on the accounts side in `props::accounts`.)
                if self.account_exists(&ctx.key.key).await? {
                    return Err(HookError::validation(format!(
                        "alias address {:?} is already a real account — an address cannot be \
                     both an account and an alias (it would shadow the account's mail)",
                        ctx.key.key
                    )));
                }
                if !self.account_exists(&target).await? {
                    return Err(HookError::validation(format!(
                        "alias target {target:?} is not a maild.accounts row — an alias must \
                     point to a real local account; off-site forwarding is not permitted"
                    )));
                }
                if !unique.insert(target) {
                    return Err(HookError::validation("duplicate alias target"));
                }
            }

            // Cross-namespace hooks can race with account creation/removal.
            // Delivery checks mailboxes first and revalidates every target,
            // so a raced row cannot shadow an account or forward off-site.
            Ok(())
        })
    }
}

/// Wire the `maild.aliases` namespace into the substrate. Returns the
/// runtime so the caller can wire its store into the accounts hook's
/// reciprocal alias collision check.
pub fn register(
    router: &mut PropsRouter,
    store: &Arc<SqliteStore>,
    accounts_runtime: Arc<Runtime>,
    vtokens: Arc<VtokenStore>,
) -> Result<Arc<Runtime>> {
    let hooks = Hooks::new(AliasesHooks::new(accounts_runtime, vtokens));
    let spec = spec(hooks);
    store
        .register_namespace(&spec, Arc::new(JsonValuesMapping::new(namespace_name())))
        .map_err(|e| anyhow::anyhow!("register aliases namespace in store: {e}"))?;
    let runtime = Arc::new(Runtime::new(router.service(), spec, store.clone()));
    router
        .register(runtime.clone())
        .map_err(|e| anyhow::anyhow!("register aliases runtime on router: {e}"))?;
    Ok(runtime)
}

/// Resolve `addr` through the alias table. `Ok(Some(target))` if `addr`
/// is an enabled alias, `Ok(None)` if it is genuinely not an alias
/// (missing or disabled row), and `Err` on a **transient store read
/// failure** — callers MUST distinguish the two so a transient fault
/// doesn't masquerade as "not an alias" (an inbound recipient would then
/// hard-`550` instead of a retriable `451`; an outbound sender must
/// fail closed). Single-hop by construction: exactly one lookup, never
/// follows the target onward, so a (racily-committed) cyclic/chained row
/// can never loop or fan out here.
pub async fn resolve_alias(runtime: &Arc<Runtime>, addr: &str) -> Result<Option<String>> {
    Ok(resolve_targets(runtime, addr)
        .await?
        .and_then(|targets| targets.into_iter().next()))
}

fn targets_from_value(value: &PropValue) -> Result<Vec<String>> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("invalid alias record"))?;
    if let Some(PropValue::List(targets)) = obj.get("targets")
        && !targets.is_empty()
    {
        anyhow::ensure!(targets.len() <= 32, "alias target count exceeds 32");
        return targets
            .iter()
            .map(|v| match v {
                PropValue::String(s) => Ok(s.clone()),
                _ => Err(anyhow::anyhow!("alias targets must be email strings")),
            })
            .collect();
    }
    match obj.get("target") {
        Some(PropValue::String(s)) => Ok(vec![s.clone()]),
        _ => Err(anyhow::anyhow!("target is required")),
    }
}

/// Exact alias lookup only: catch-alls never grant a sender identity.
async fn resolve_targets(runtime: &Arc<Runtime>, addr: &str) -> Result<Option<Vec<String>>> {
    exact_targets(runtime.store().as_ref(), addr).await
}

async fn exact_targets(store: &dyn PropertyStore, addr: &str) -> Result<Option<Vec<String>>> {
    for addr in crate::smtp::envelope::mailbox_addresses(&canon(addr)) {
        if let Some(targets) = lookup_targets(store, &addr).await? {
            return Ok(Some(targets));
        }
    }
    Ok(None)
}

/// Chat addresses name one local person. Look up only the exact key.
pub(crate) async fn chat_target(store: &dyn PropertyStore, addr: &str) -> Result<Option<String>> {
    if !crate::smtp::envelope::valid_address(addr, false) {
        return Ok(None);
    }
    #[cfg(test)]
    CHAT_TARGET_READS.with(|reads| reads.set(reads.get() + 1));
    let Some(value) = enabled_alias(store, addr).await? else {
        return Ok(None);
    };
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let Some(PropValue::String(primary)) = obj.get("target") else {
        return Ok(None);
    };
    if let Ok(targets) = targets_from_value(&value)
        && let [target] = targets.as_slice()
        && target == primary
        && crate::smtp::envelope::valid_address(target, false)
    {
        return Ok(Some(canon(target)));
    }
    Ok(None)
}

#[cfg(test)]
thread_local! {
    pub(crate) static CHAT_TARGET_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

async fn lookup_targets(store: &dyn PropertyStore, addr: &str) -> Result<Option<Vec<String>>> {
    enabled_alias(store, addr)
        .await?
        .map(|value| {
            Ok(targets_from_value(&value)?
                .into_iter()
                .map(|target| canon(&target))
                .collect())
        })
        .transpose()
}

async fn enabled_alias(store: &dyn PropertyStore, addr: &str) -> Result<Option<PropValue>> {
    let key = RecordKey::collection(namespace_name(), canon(addr));
    // `store().get()` yields a snapshot whose `.value` is the `Record`;
    // the record's own `.value` is the `PropValue` body. NotFound is a
    // clean "not an alias"; any other error is transient.
    let snap = match store.get(&key).await {
        Ok(s) => s,
        Err(::props::store::StoreError::NotFound) => return Ok(None),
        Err(e) => return Err(anyhow::anyhow!("aliases store read failed: {e}")),
    };
    Ok(is_enabled(&snap.value.value)
        .unwrap_or(false)
        .then_some(snap.value.value))
}

/// Whether `addr` is an enabled alias that leads to `owner` and to nobody else.
/// Read the same mapping on the admission transaction. Opening a second
/// property-store transaction here would race an alias edit.
pub(crate) fn own_alias(conn: &rusqlite::Connection, addr: &str, owner: &str) -> Result<bool> {
    let owner = canon(owner);
    Ok(alias_targets(conn, addr)?.is_some_and(|targets| {
        !targets.is_empty() && targets.iter().all(|target| names(target, &owner))
    }))
}

/// Resolve just the exact keys named by one calendar document.
pub(crate) fn calendar_aliases<'a>(
    conn: &rusqlite::Connection,
    addresses: impl Iterator<Item = &'a str>,
    owner: &str,
) -> Result<HashSet<&'a str>> {
    let mut domains = HashMap::new();
    let choices: Vec<_> = addresses
        .map(|address| {
            // Invitation addresses have already been normalised by the codec.
            let variants: Vec<_> = address
                .rsplit_once('@')
                .into_iter()
                .flat_map(|(local, domain)| {
                    domains
                        .entry(domain)
                        .or_insert_with(|| crate::smtp::envelope::mailbox_domains(domain))
                        .as_ref()
                        .into_iter()
                        .flatten()
                        .filter(|variant| variant.as_str() != domain)
                        .map(|variant| format!("{local}@{variant}"))
                        .collect::<Vec<_>>()
                })
                .collect();
            (address, variants)
        })
        .collect();
    if choices.is_empty() {
        return Ok(HashSet::new());
    }
    let keys: HashSet<_> = choices
        .iter()
        .flat_map(|(address, variants)| {
            std::iter::once(*address).chain(variants.iter().map(String::as_str))
        })
        .collect();
    let mut stmt = conn.prepare_cached(
        "SELECT key,value_json FROM __props_values
         WHERE namespace=?1 AND key IN (SELECT value FROM json_each(?2))",
    )?;
    let mut rows = stmt.query(rusqlite::params![NAMESPACE, serde_json::to_string(&keys)?])?;
    let mut enabled = HashMap::new();
    let mut unreadable = 0;
    while let Some(row) = rows.next()? {
        let value = row
            .get_ref(1)?
            .as_str()
            .ok()
            .and_then(|text| serde_json::from_str::<PropValue>(text).ok());
        match value.as_ref().and_then(is_enabled) {
            Some(false) => {}
            Some(true) => match targets_from_value(value.as_ref().expect("enabled value")) {
                Ok(targets) => {
                    enabled.insert(
                        row.get::<_, String>(0)?,
                        targets.iter().any(|target| names(target, owner)),
                    );
                }
                Err(_) => unreadable += 1,
            },
            None => unreadable += 1,
        }
    }
    if unreadable != 0 {
        tracing::warn!(count = unreadable, "ignored unreadable calendar alias keys");
    }
    Ok(choices
        .into_iter()
        .filter_map(|(address, keys)| {
            enabled
                .get(address)
                .or_else(|| keys.iter().find_map(|key| enabled.get(key)))
                .copied()
                .unwrap_or(false)
                .then_some(address)
        })
        .collect())
}

fn alias_targets(conn: &rusqlite::Connection, addr: &str) -> Result<Option<Vec<String>>> {
    use ::props::sqlite::SqliteTableMapping;

    if addr.starts_with('@') {
        return Ok(None);
    }
    let mapping = JsonValuesMapping::new(namespace_name());
    for key in crate::smtp::envelope::mailbox_addresses(&canon(addr)) {
        if let Some(value) = mapping.read(conn, &key)?
            && is_enabled(&value).unwrap_or(false)
        {
            return Ok(Some(targets_from_value(&value)?));
        }
    }
    Ok(None)
}

pub(crate) fn is_enabled(value: &PropValue) -> Option<bool> {
    match value.as_object()?.get("enabled") {
        Some(PropValue::Bool(b)) => Some(*b),
        // Field absent ⇒ schema default (true).
        None => Some(true),
        _ => None,
    }
}

/// Every mailbox behind an alias is gone. Unlike a store error, this lasts.
#[derive(Debug)]
pub(crate) struct NoLocalTargets(String);

impl std::fmt::Display for NoLocalTargets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(addr) = self;
        write!(
            f,
            "alias {addr} has no remaining local targets; forwarding refused"
        )
    }
}

impl std::error::Error for NoLocalTargets {}

/// Mailboxes win, then exact aliases, then the domain catch-all. All targets
/// must still exist locally at delivery time, including after account removal.
pub async fn recipient_accounts(
    runtime: &Arc<Runtime>,
    conn: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    addr: &str,
) -> Result<Vec<crate::db::account::Account>> {
    let addr = canon(addr);
    if let Some(account) = mailbox_account(conn, &addr).await? {
        return Ok(vec![account]);
    }
    let targets = match resolve_targets(runtime, &addr).await? {
        Some(targets) => Some(targets),
        None => match addr.rsplit_once('@') {
            Some((_, domain)) => resolve_targets(runtime, &format!("@{domain}")).await?,
            None => None,
        },
    };
    let mut accounts = Vec::new();
    if let Some(targets) = targets {
        for target in targets {
            let Some(account) = mailbox_account(conn, &target).await? else {
                tracing::error!(alias = %addr, target = %target,
                    "Alias target is no longer a local mailbox; skipping target, forwarding refused");
                continue;
            };
            if !accounts
                .iter()
                .any(|existing: &crate::db::account::Account| existing.id == account.id)
            {
                accounts.push(account);
            }
        }
        if accounts.is_empty() {
            return Err(NoLocalTargets(addr).into());
        }
    }
    Ok(accounts)
}

async fn mailbox_account(
    conn: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    addr: &str,
) -> Result<Option<crate::db::account::Account>> {
    for mailbox in crate::smtp::envelope::mailbox_addresses(addr) {
        if let Some(account) = crate::db::account::get_by_email(conn, &mailbox).await? {
            return Ok(Some(account));
        }
    }
    Ok(None)
}

/// Whether `addr` itself names a mailbox or an enabled alias; a domain catch-all
/// does not count. Such an address is never a private token address, even when it
/// has the shape of one.
pub async fn is_named(
    runtime: &Arc<Runtime>,
    conn: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    addr: &str,
) -> Result<bool> {
    let addr = canon(addr);
    Ok(mailbox_account(conn, &addr).await?.is_some()
        || resolve_targets(runtime, &addr).await?.is_some())
}

/// Whether an account or an alias row, disabled ones included, has this address.
pub async fn address_in_use(
    accounts: &Arc<dyn PropertyStore>,
    aliases: &Arc<dyn PropertyStore>,
    addr: &str,
) -> Result<bool> {
    for spelling in crate::smtp::envelope::mailbox_addresses(&canon(addr)) {
        for (store, namespace) in [
            (accounts, crate::props::accounts::namespace_name()),
            (aliases, namespace_name()),
        ] {
            let key = RecordKey::collection(namespace, spelling.clone());
            match store.get(&key).await {
                Ok(_) => return Ok(true),
                Err(StoreError::NotFound) => {}
                Err(e) => return Err(anyhow::anyhow!("address lookup failed: {e}")),
            }
        }
    }
    Ok(false)
}

/// Rewrite-before-lookup helper for the inbound recipient sites: the
/// canonical alias target if `addr` is an alias, else the **original**
/// `addr` unchanged. Falling back to the original (not `canon(addr)`)
/// keeps the non-alias path byte-identical to the pre-alias code — only
/// an actual alias rewrites the recipient. Propagates a transient
/// store error (`Err`) so inbound callers can return a retriable reject
/// rather than silently treating the recipient as a non-alias.
pub async fn resolve_recipient(runtime: &Arc<Runtime>, addr: &str) -> Result<String> {
    Ok(resolve_alias(runtime, addr)
        .await?
        .unwrap_or_else(|| addr.to_string()))
}

fn names(address: &str, account: &str) -> bool {
    crate::smtp::envelope::mailbox_addresses(&canon(address))
        .iter()
        .any(|a| a == account)
}

/// Primary first. Recheck each listed key against the live From rule.
pub(crate) async fn sender_addresses(
    store: &dyn PropertyStore,
    account: &str,
) -> Result<Vec<String>> {
    let account = canon(account);
    let mut addresses = std::collections::BTreeSet::new();
    for record in store.list(&namespace_name()).await?.value {
        let address = canon(&record.key.key);
        // The list names every alias of the server: look up only those of this account.
        if address != account
            && (names(&address, &account)
                || targets_from_value(&record.value)
                    .is_ok_and(|targets| targets.iter().any(|t| names(t, &account))))
            && may_send_as(store, &address, &account).await?
        {
            addresses.insert(address);
        }
    }
    Ok(std::iter::once(account).chain(addresses).collect())
}

/// True if `from` is an authorized sender for the authenticated account
/// `authed` — its own address, or an enabled alias whose target is that
/// account. Both compared in canonical form. **Fails closed**: a
/// transient alias-store error returns `false` (an unverifiable sender
/// is not authorized — never lets a `From` through on a read fault).
pub async fn sender_authorized(runtime: &Arc<Runtime>, from: &str, authed: &str) -> bool {
    may_send_as(runtime.store().as_ref(), from, authed)
        .await
        .unwrap_or(false)
}

async fn may_send_as(store: &dyn PropertyStore, from: &str, authed: &str) -> Result<bool> {
    let from_c = canon(from);
    let authed_c = canon(authed);
    if crate::smtp::envelope::mailbox_addresses(&from_c).contains(&authed_c) {
        return Ok(true);
    }
    if from_c.starts_with('@') {
        return Ok(false);
    }
    Ok(exact_targets(store, &from_c).await?.is_some_and(|targets| {
        targets
            .iter()
            .any(|target| crate::smtp::envelope::mailbox_addresses(target).contains(&authed_c))
    }))
}

/// True if `email` (canonical) has a `maild.accounts` row. Best-effort:
/// a transient read error returns `false` (used only by the diagnostic).
async fn account_row_exists(accounts_runtime: &Arc<Runtime>, email: &str) -> bool {
    for email in crate::smtp::envelope::mailbox_addresses(email) {
        let key = RecordKey::collection(crate::props::accounts::namespace_name(), email);
        if accounts_runtime.store().get(&key).await.is_ok() {
            return true;
        }
    }
    false
}

/// Startup reconciliation diagnostic for the account/alias disjointness
/// invariant (see the TOCTOU note in `before_set`). Walks every alias row
/// and logs LOUDLY when it finds a violation that a concurrent-write race
/// could have left behind:
///
/// * **shadow** — the alias KEY is also a live account, so mail to that
///   address resolves to the alias target and the target can submit
///   `From:` it, hijacking the real account;
/// * **dangling** — the alias TARGET is not a live account, so mail to
///   the alias bounces.
///
/// Informational only: the daemon does NOT auto-repair (no silent
/// mutation of operator intent). The operator fixes it with
/// `maild alias remove` / `add`. Running this at startup stops a
/// raced dual-state from sitting silently across a restart.
/// Detection half of [`reconcile_diagnostic`], split out so it is unit-
/// testable without capturing logs. Returns `(shadows, dangling)` where
/// `shadows` are alias keys that are ALSO accounts and `dangling` are
/// `(alias_key, target)` pairs whose target is not an account.
async fn compute_alias_conflicts(
    aliases_runtime: &Arc<Runtime>,
    accounts_runtime: &Arc<Runtime>,
) -> Result<(Vec<String>, Vec<(String, String)>)> {
    let snap = aliases_runtime
        .store()
        .list(&namespace_name())
        .await
        .map_err(|e| anyhow::anyhow!("list maild.aliases for reconciliation: {e}"))?;
    let mut shadows: Vec<String> = Vec::new();
    let mut dangling: Vec<(String, String)> = Vec::new();
    for record in &snap.value {
        let key = record.key.key.clone();
        if account_row_exists(accounts_runtime, &key).await {
            shadows.push(key.clone());
        }
        for target in targets_from_value(&record.value)? {
            if !account_row_exists(accounts_runtime, &target).await {
                dangling.push((key.clone(), target));
            }
        }
    }
    Ok((shadows, dangling))
}

pub async fn reconcile_diagnostic(
    aliases_runtime: &Arc<Runtime>,
    accounts_runtime: &Arc<Runtime>,
) -> Result<()> {
    let (shadows, dangling) = compute_alias_conflicts(aliases_runtime, accounts_runtime).await?;
    if shadows.is_empty() && dangling.is_empty() {
        tracing::info!("maild.aliases reconciliation: clean (no account/alias conflicts)");
    } else {
        tracing::warn!(
            ?shadows,
            ?dangling,
            "maild.aliases reconciliation found account/alias conflicts — repair via \
             `maild alias remove`/`add`. SHADOWS (alias key is also a real account) \
             hijack that account's mail + From-identity; DANGLING (target is not an account) \
             bounce. These can only arise from a privileged concurrent-write race on one \
             address (see the before_set TOCTOU note)."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::props::record::{Actor, Version};
    use ::props::runtime::SetOpts;
    use ::props::sqlite::SqliteStore;
    use ::props::store::MergeMode;
    use rusqlite::Connection;
    use std::collections::BTreeMap;

    #[test]
    fn canon_lowercases_and_trims() {
        assert_eq!(canon("  MC@Example.COM "), "mc@example.com");
        assert_eq!(canon("admin@example.com"), "admin@example.com");
    }

    fn ctx(key: &str, body: Option<&[(&str, PropValue)]>) -> HookCtx {
        let new = body.map(|pairs| {
            let mut m = BTreeMap::new();
            for (k, v) in pairs {
                m.insert((*k).to_string(), v.clone());
            }
            PropValue::Object(m)
        });
        HookCtx {
            key: RecordKey::collection(namespace_name(), key),
            old: None,
            new,
            version: Version::zero(),
            actor: Actor::service("test").expect("valid actor"),
            merge: Some(MergeMode::Replace),
            origin: ::props::WriteOrigin::caller(),
        }
    }

    fn body(target: &str) -> Vec<(&'static str, PropValue)> {
        // address is filled by the caller's key; leak a 'static-ish set.
        vec![
            ("target", PropValue::String(target.to_string())),
            ("enabled", PropValue::Bool(true)),
        ]
    }

    /// Stand-in `maild.accounts` namespace over `store`, seeded with
    /// `emails` as existing accounts. `account_exists` only does a
    /// `store().get()` / NotFound on the accounts namespace key, so a
    /// trivial namespace registered under `accounts::namespace_name()` is
    /// a faithful substitute for the real (Saga + mailstore) accounts
    /// namespace in these unit tests.
    async fn standin_accounts(
        store: &Arc<SqliteStore>,
        router: &mut PropsRouter,
        emails: &[&str],
    ) -> Arc<Runtime> {
        let schema = PropertySchema::new(vec![FieldSchema {
            name: "email".into(),
            ty: FieldType::Email,
            default: None,
            secret: false,
            help: String::new(),
            since: None,
            until: None,
            validators: Vec::new(),
        }]);
        let mut spec = NamespaceSpec::new(
            crate::props::accounts::namespace_name(),
            schema,
            Cardinality::Collection {
                primary_key_field: "email".into(),
            },
            StorageBackendKind::SqliteTable {
                table: "__props_values".into(),
            },
        );
        spec.lifecycle = NamespaceLifecycle::Simple;
        spec.hooks = Hooks::noop();
        store
            .register_namespace(
                &spec,
                Arc::new(JsonValuesMapping::new(
                    crate::props::accounts::namespace_name(),
                )),
            )
            .expect("register stand-in accounts");
        let rt = Arc::new(Runtime::new(router.service(), spec, store.clone()));
        router
            .register(rt.clone())
            .expect("router register stand-in");
        for email in emails {
            let mut m = BTreeMap::new();
            m.insert("email".to_string(), PropValue::String((*email).to_string()));
            rt.set(
                RecordKey::collection(
                    crate::props::accounts::namespace_name(),
                    (*email).to_string(),
                ),
                PropValue::Object(m),
                SetOpts {
                    expected_version: Some(Version::zero()),
                    merge: MergeMode::Replace,
                    actor: Actor::service("test").expect("valid actor"),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .expect("seed stand-in account");
        }
        rt
    }

    /// Hooks over a fresh store with no seeded accounts. The shape/canon/
    /// self-alias rejections fire before any account read, so an empty
    /// accounts table is fine for those.
    async fn empty_hooks() -> AliasesHooks {
        let conn = Connection::open_in_memory().expect("sqlite");
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
            .expect("pragmas");
        let store = Arc::new(SqliteStore::new("maild", conn).expect("store"));
        let mut router = PropsRouter::new("maild");
        let accounts_rt = standin_accounts(&store, &mut router, &[]).await;
        AliasesHooks::new(accounts_rt, VtokenStore::for_tests())
    }

    #[tokio::test]
    async fn before_set_rejects_bad_address_key() {
        let h = empty_hooks().await;
        let c = ctx("not-an-email", Some(&body("admin@example.com")));
        assert!(h.before_set(&c).await.is_err());
    }

    #[tokio::test]
    async fn an_alias_may_look_like_a_token_but_not_be_one() {
        let rt = fixture().await;
        let accounts = Arc::new(::props::memory::MemoryStore::new("maild"));
        let aliases = rt.store().clone();
        let accounts: Arc<dyn PropertyStore> = accounts;
        assert!(
            !address_in_use(&accounts, &aliases, "andrew@example.com")
                .await
                .unwrap()
        );
        set_alias(&rt, "andrew@example.com", "admin@example.com", false)
            .await
            .unwrap();
        assert!(
            address_in_use(&accounts, &aliases, "andrew@example.com")
                .await
                .unwrap()
        );

        let h = empty_hooks().await;
        let token = h
            .vtokens
            .mint_opaque(
                "example.com",
                "admin@example.com",
                "mark@example.net",
                "mark@example.net",
                "local-auth",
                "posts",
                true,
                |_| async { Ok(false) },
            )
            .await
            .unwrap()
            .token;
        let c = ctx(
            &format!("{token}@example.com"),
            Some(&body("admin@example.com")),
        );
        let e = format!("{}", h.before_set(&c).await.unwrap_err());
        assert!(e.contains("private token address"), "{e}");
    }

    #[tokio::test]
    async fn before_set_rejects_non_canonical_key() {
        let h = empty_hooks().await;
        let c = ctx("MC@example.com", Some(&body("admin@example.com")));
        let e = format!("{}", h.before_set(&c).await.unwrap_err());
        assert!(e.contains("not canonical"), "got: {e}");
    }

    #[tokio::test]
    async fn before_set_rejects_non_canonical_target() {
        let h = empty_hooks().await;
        let c = ctx("mc@example.com", Some(&body("Admin@example.com")));
        let e = format!("{}", h.before_set(&c).await.unwrap_err());
        assert!(e.contains("not canonical"), "got: {e}");
    }

    #[tokio::test]
    async fn before_set_rejects_self_alias() {
        let h = empty_hooks().await;
        let c = ctx("mc@example.com", Some(&body("mc@example.com")));
        let e = format!("{}", h.before_set(&c).await.unwrap_err());
        assert!(e.contains("self-alias"), "got: {e}");
    }

    #[tokio::test]
    async fn before_set_rejects_missing_target() {
        let h = empty_hooks().await;
        let c = ctx(
            "mc@example.com",
            Some(&[("enabled", PropValue::Bool(true))]),
        );
        assert!(h.before_set(&c).await.is_err());
    }

    #[tokio::test]
    async fn alias_writer_rejects_a_single_target_list_without_target() {
        let runtime = fixture().await;
        let address = "list@example.com";
        let key = RecordKey::collection(namespace_name(), address);
        let value = PropValue::Object(BTreeMap::from([
            ("address".into(), PropValue::String(address.into())),
            (
                "targets".into(),
                PropValue::List(vec![PropValue::String("admin@example.com".into())]),
            ),
        ]));
        let error = runtime
            .set(
                key.clone(),
                value,
                SetOpts {
                    expected_version: Some(Version::zero()),
                    merge: MergeMode::Replace,
                    actor: Actor::service("test").unwrap(),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("target"), "{error}");
        assert!(matches!(
            runtime.store().get(&key).await,
            Err(StoreError::NotFound)
        ));
    }

    // ── integration: registered namespace + stand-in accounts ──────────
    /// Returns the aliases runtime over a store whose `maild.accounts`
    /// stand-in is seeded with `accounts` (the valid alias targets).
    async fn fixture_with(accounts: &[&str]) -> Arc<Runtime> {
        let conn = Connection::open_in_memory().expect("sqlite");
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
            .expect("pragmas");
        let store = Arc::new(SqliteStore::new("maild", conn).expect("store"));
        let mut router = PropsRouter::new("maild");
        let accounts_rt = standin_accounts(&store, &mut router, accounts).await;
        register(&mut router, &store, accounts_rt, VtokenStore::for_tests())
            .expect("register aliases")
    }

    /// The common case: `admin@example.com` is the only seeded account.
    async fn fixture() -> Arc<Runtime> {
        fixture_with(&["admin@example.com"]).await
    }

    /// Like `fixture_with` but also returns the store + accounts runtime
    /// so a test can seed a raced dual-state (the stand-in accounts ns
    /// has noop hooks, so it accepts a colliding row `before_set` would
    /// reject in production).
    async fn fixture_full(accounts: &[&str]) -> (Arc<Runtime>, Arc<Runtime>) {
        let conn = Connection::open_in_memory().expect("sqlite");
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
            .expect("pragmas");
        let store = Arc::new(SqliteStore::new("maild", conn).expect("store"));
        let mut router = PropsRouter::new("maild");
        let accounts_rt = standin_accounts(&store, &mut router, accounts).await;
        let aliases_rt = register(
            &mut router,
            &store,
            accounts_rt.clone(),
            VtokenStore::for_tests(),
        )
        .expect("register");
        (aliases_rt, accounts_rt)
    }

    async fn seed_standin_account(accounts_rt: &Arc<Runtime>, email: &str) {
        let mut m = BTreeMap::new();
        m.insert("email".to_string(), PropValue::String(email.to_string()));
        accounts_rt
            .set(
                RecordKey::collection(crate::props::accounts::namespace_name(), email.to_string()),
                PropValue::Object(m),
                SetOpts {
                    expected_version: Some(Version::zero()),
                    merge: MergeMode::Replace,
                    actor: Actor::service("test").expect("valid actor"),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .expect("seed standin account");
    }

    #[tokio::test]
    async fn reconcile_diagnostic_flags_a_raced_shadow() {
        let (aliases_rt, accounts_rt) = fixture_full(&["admin@example.com"]).await;
        set_alias(&aliases_rt, "mc@example.com", "admin@example.com", true)
            .await
            .expect("clean alias");
        // Clean to start.
        let (shadows, dangling) = compute_alias_conflicts(&aliases_rt, &accounts_rt)
            .await
            .expect("compute");
        assert!(shadows.is_empty() && dangling.is_empty(), "clean state");

        // Simulate the raced dual-state the before_set guards normally
        // prevent: make `mc@` ALSO an account (the stand-in's noop hooks
        // accept the colliding row a real `accounts.before_set` would
        // reject) → `mc@` is now a SHADOW the diagnostic must surface.
        seed_standin_account(&accounts_rt, "mc@example.com").await;
        let (shadows, dangling) = compute_alias_conflicts(&aliases_rt, &accounts_rt)
            .await
            .expect("compute after shadow");
        assert_eq!(
            shadows,
            vec!["mc@example.com".to_string()],
            "shadow detected"
        );
        assert!(dangling.is_empty(), "target admin@ is still a real account");
    }

    #[tokio::test]
    async fn reconcile_diagnostic_checks_every_fanout_target() {
        let (aliases, accounts) = fixture_full(&["admin@example.com", "boss@example.com"]).await;
        let body = PropValue::Object(BTreeMap::from([
            (
                "address".into(),
                PropValue::String("team@example.com".into()),
            ),
            (
                "target".into(),
                PropValue::String("admin@example.com".into()),
            ),
            (
                "targets".into(),
                PropValue::List(vec![
                    PropValue::String("admin@example.com".into()),
                    PropValue::String("boss@example.com".into()),
                ]),
            ),
        ]));
        aliases
            .set(
                RecordKey::collection(namespace_name(), "team@example.com"),
                body,
                SetOpts {
                    expected_version: Some(Version::zero()),
                    merge: MergeMode::Replace,
                    actor: Actor::service("test").unwrap(),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .unwrap();
        let key =
            RecordKey::collection(crate::props::accounts::namespace_name(), "boss@example.com");
        let version = accounts.store().get(&key).await.unwrap().value.version;
        accounts
            .delete(
                key,
                ::props::DeleteOpts {
                    expected_version: Some(version),
                    actor: Actor::service("test").unwrap(),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .unwrap();
        let (shadows, dangling) = compute_alias_conflicts(&aliases, &accounts).await.unwrap();
        assert!(shadows.is_empty());
        assert_eq!(
            dangling,
            vec![("team@example.com".into(), "boss@example.com".into())]
        );
    }

    async fn set_alias(
        rt: &Arc<Runtime>,
        addr: &str,
        target: &str,
        enabled: bool,
    ) -> anyhow::Result<()> {
        let mut m = BTreeMap::new();
        m.insert("address".to_string(), PropValue::String(addr.to_string()));
        m.insert("target".to_string(), PropValue::String(target.to_string()));
        m.insert("enabled".to_string(), PropValue::Bool(enabled));
        rt.set(
            RecordKey::collection(namespace_name(), addr.to_string()),
            PropValue::Object(m),
            SetOpts {
                expected_version: Some(Version::zero()),
                merge: MergeMode::Replace,
                actor: Actor::service("test").expect("valid actor"),
                cause: None,
                ts_ms: 0,
            },
        )
        .await
        .map(|_| ())
        .map_err(|e| anyhow::anyhow!("{e}"))
    }

    #[tokio::test]
    async fn resolve_and_sender_authz_round_trip() {
        let rt = fixture().await;
        set_alias(&rt, "mc@example.com", "admin@example.com", true)
            .await
            .expect("set alias");

        // Inbound resolve, case-insensitive on the alias key.
        assert_eq!(
            resolve_alias(&rt, "mc@example.com")
                .await
                .unwrap()
                .as_deref(),
            Some("admin@example.com")
        );
        assert_eq!(
            resolve_alias(&rt, "MC@EXAMPLE.COM")
                .await
                .unwrap()
                .as_deref(),
            Some("admin@example.com"),
            "mixed-case alias resolves identically"
        );
        // resolve_recipient passes a non-alias through UNCHANGED (case kept).
        assert_eq!(
            resolve_recipient(&rt, "Other@example.com").await.unwrap(),
            "Other@example.com"
        );
        assert_eq!(
            resolve_recipient(&rt, "mc@example.com").await.unwrap(),
            "admin@example.com"
        );

        // Outbound: admin@ may send as itself and as its alias mc@; a
        // foreign / unrelated address may not.
        let store = rt.store();
        assert_eq!(
            sender_addresses(store.as_ref(), "Admin@example.com")
                .await
                .unwrap(),
            ["admin@example.com", "mc@example.com"]
        );
        assert_eq!(
            sender_addresses(store.as_ref(), "other@example.com")
                .await
                .unwrap(),
            ["other@example.com"]
        );
        assert!(sender_authorized(&rt, "admin@example.com", "admin@example.com").await);
        assert!(sender_authorized(&rt, "MC@example.com", "admin@example.com").await);
        assert!(!sender_authorized(&rt, "mc@example.com", "someone@example.com").await);
        assert!(!sender_authorized(&rt, "evil@example.com", "admin@example.com").await);
    }

    #[tokio::test]
    async fn disabled_alias_resolves_to_nothing() {
        let rt = fixture().await;
        set_alias(&rt, "mc@example.com", "admin@example.com", false)
            .await
            .expect("set disabled alias");
        assert_eq!(resolve_alias(&rt, "mc@example.com").await.unwrap(), None);
        // …and an authenticated account can't borrow a disabled alias.
        assert!(!sender_authorized(&rt, "mc@example.com", "admin@example.com").await);
    }

    #[tokio::test]
    async fn account_alias_disjointness_enforced() {
        // admin@ + boss@ are accounts; mc@ / sales@ / ghost@ are not.
        let rt = fixture_with(&["admin@example.com", "boss@example.com"]).await;

        // OK: a non-account key pointing at a real account.
        set_alias(&rt, "mc@example.com", "admin@example.com", true)
            .await
            .expect("alias to a real account");
        // A second independent alias to the same real account is fine.
        set_alias(&rt, "sales@example.com", "admin@example.com", true)
            .await
            .expect("independent alias to same target");

        // REJECT: target is not a real account (would deliver into a void).
        let dead = set_alias(&rt, "x@example.com", "ghost@example.com", true)
            .await
            .unwrap_err();
        assert!(
            format!("{dead}").contains("not a maild.accounts row"),
            "got: {dead}"
        );

        // REJECT: alias KEY is itself a real account (would shadow it).
        let shadow = set_alias(&rt, "admin@example.com", "boss@example.com", true)
            .await
            .unwrap_err();
        assert!(
            format!("{shadow}").contains("already a real account"),
            "got: {shadow}"
        );

        // No chaining is possible by construction: a target is always an
        // account and an account is never an alias key, so `mc@` (a key)
        // can never appear as another alias's target — `x@ -> mc@` is
        // rejected for the same "not a maild.accounts row" reason.
        let chain = set_alias(&rt, "x@example.com", "mc@example.com", true)
            .await
            .unwrap_err();
        assert!(
            format!("{chain}").contains("not a maild.accounts row"),
            "got: {chain}"
        );
    }
}
