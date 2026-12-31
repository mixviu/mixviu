// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::store::{Accepted, Store, canonical, valid_operation_id};
use serde_json::{Value, json};
use settings::*;

#[path = "authority/import.rs"]
mod import;

/// What a settingsd serves from (F1, design §5.4).
pub enum Role {
    /// The machine's one authority: the profile store, the only writer.
    Authority(Store),
    /// A desk's mirror of the authority on `node`: reads from its sealed
    /// cache; writes are the authority's (forwarded in S7, refused until).
    Mirror { node: String },
}

pub struct Authority {
    pub role: Role,
    pub accepted: Accepted,
    pub snapshot: Snapshot,
    pub published: Option<Revision>,
    /// The 1.0.0 topics: each one's content and the revision that last
    /// changed it ([`crate::publication`]).
    pub board: crate::publication::Board,
    /// The latest accepted transition, or a fence when a delta was missed.
    pub(crate) delta: Option<topics::DeltaBody>,
    pub(crate) delta_publish_failures: u64,
    /// A mirror that is not attached to its authority: it serves its cache
    /// and reports `stale`. Never set on the authority.
    pub stale: bool,
    /// In-memory sidecar: the accent per context, derived from the same design
    /// as `snapshot.effective`. Never serialised; it is not part of the sealed
    /// `Snapshot` or `Effective`. Rebuilt wherever `snapshot` is rebuilt.
    accents: Accents,
    /// Completed palette work for this accepted record, bounded to dark/light.
    /// A caller abandoning its reply must not make the next read recompile it.
    /// Cleared with the publication board whenever the accepted record changes.
    /// Two invariants keep it fresh: palette compilation is a pure function of
    /// (`accepted.values`, `accepted.embedded_source`, mode), and every path
    /// that replaces `accepted` goes through `stage_with`, which clears this
    /// map. A palette input read from elsewhere (a file, ambient state) needs
    /// its own invalidation here.
    pub(crate) palettes: std::collections::BTreeMap<String, Value>,
}
impl Authority {
    pub fn new(store: Store, accepted: Accepted) -> anyhow::Result<Self> {
        accepted.check(&accepted.binding)?;
        Self::serving(Role::Authority(store), accepted)
    }
    /// A mirror serving `cache`, which [`crate::mirror::open`] verified.
    pub fn mirror(cache: &crate::mirror::Cache) -> anyhow::Result<Self> {
        Self::serving(
            Role::Mirror {
                node: cache.authority.clone(),
            },
            cache.accepted(),
        )
    }
    fn serving(role: Role, accepted: Accepted) -> anyhow::Result<Self> {
        let (effective, accents) = accepted.interpretation()?;
        let snapshot = snapshot(&accepted, effective)?;
        let stale = matches!(role, Role::Mirror { .. });
        let mut serving = Self {
            role,
            accepted,
            snapshot,
            published: None,
            board: Default::default(),
            delta: None,
            delta_publish_failures: 0,
            stale,
            accents,
            palettes: Default::default(),
        };
        serving.stage();
        Ok(serving)
    }
    /// A mirror takes its authority's pushed record, keeping what it has
    /// published, and stamps each topic as the authority did. Returns the
    /// topics that moved.
    pub fn adopt(
        &mut self,
        cache: &crate::mirror::Cache,
        changed_at: &std::collections::BTreeMap<String, Revision>,
    ) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(
            matches!(&self.role, Role::Mirror { node } if *node == cache.authority),
            "only a mirror of {} adopts its record",
            cache.authority
        );
        let accepted = cache.accepted();
        let (effective, accents) = accepted.interpretation()?;
        let next_snapshot = snapshot(&accepted, effective)?;
        self.stage_delta(&accepted, &next_snapshot, &accents);
        self.snapshot = next_snapshot;
        self.accepted = accepted;
        self.accents = accents;
        Ok(self.stage_with(Some(changed_at)))
    }
    /// Stage the event before replacing the accepted state, after the write
    /// or mirror adoption has succeeded. A load or a no-op has no event.
    fn stage_delta(&mut self, next: &Accepted, snapshot: &Snapshot, accents: &Accents) {
        let prev = self.accepted.revision;
        if self.delta.is_some() || self.accepted.incarnation != next.incarnation {
            self.delta = Some(Self::delta_fence(next));
            return;
        }
        if next.revision <= prev {
            return;
        }
        let before = self.resolved();
        let mode = topics::resolved_mode(&next.values);
        let accent = accents
            .get(settings::appearance::APPEARANCE_CONTEXT)
            .map(hex);
        let mut resolved = serde_json::Map::new();
        if mode != before.mode {
            resolved.insert("mode".into(), json!(mode));
        }
        if accent != before.accent {
            resolved.insert("accent".into(), json!(accent));
        }
        if snapshot.source_digest != self.snapshot.source_digest {
            resolved.insert("source_digest".into(), json!(snapshot.source_digest));
        }
        self.delta = Some(topics::DeltaBody {
            schema: 1,
            binding: next.binding.clone(),
            incarnation: next.incarnation.clone(),
            prev,
            revision: next.revision,
            changed: topics::changed_values(&self.accepted.values, &next.values),
            resolved,
        });
    }

    fn delta_fence(accepted: &Accepted) -> topics::DeltaBody {
        topics::DeltaBody {
            schema: 1,
            binding: accepted.binding.clone(),
            incarnation: accepted.incarnation.clone(),
            prev: accepted.revision,
            revision: accepted.revision,
            changed: Default::default(),
            resolved: Default::default(),
        }
    }

    pub(crate) fn fence_delta(&mut self) {
        self.delta = Some(Self::delta_fence(&self.accepted));
    }

    /// The desktop's resolved accent, `#rrggbb`.
    pub(crate) fn accent_hex(&self) -> Option<String> {
        self.accents
            .get(settings::appearance::APPEARANCE_CONTEXT)
            .map(hex)
    }
    /// The store's outcome of its last write is unknown: no publication or
    /// mutation until a restart reads it back.
    pub fn recovering(&self) -> bool {
        matches!(&self.role, Role::Authority(store) if store.recovering)
    }
    fn restored(&self) -> bool {
        matches!(&self.role, Role::Authority(store) if store.restored)
    }
    fn target(&self, binding: &Binding) -> Result<(), Value> {
        if binding != &self.accepted.binding {
            Err(json!({"status":"wrong_target","binding":self.accepted.binding}))
        } else {
            Ok(())
        }
    }
    /// `settings.get` in one of contract 1.0.0's views, with the store's
    /// publication and recovery state.
    pub fn read(&self, request: ReadRequest) -> Result<Value, Value> {
        self.target(&request.binding)?;
        let mut answer = self.read_v1(&request)?;
        answer["publication_pending"] = (self.published != Some(self.accepted.revision)).into();
        answer["recovering"] = self.recovering().into();
        answer["restored_from_backup"] = self.restored().into();
        if request.view == View::Values {
            answer["stale"] = self.stale.into();
        }
        Ok(answer)
    }
    pub fn status(&self, binding: &Binding, operation: Option<&str>) -> Result<Value, Value> {
        self.target(binding)?;
        let receipt =
            operation.and_then(|id| self.accepted.receipts.iter().find(|r| r.operation_id == id));
        let (role, authority, stale) = match &self.role {
            Role::Authority(_) => ("authority", self.accepted.binding.instance.as_str(), false),
            // Stale until attached: then each push keeps it current.
            Role::Mirror { node } => ("mirror", node.as_str(), self.stale),
        };
        Ok(
            json!({"status": if operation.is_some() && receipt.is_none() {"unknown_operation"} else {"current"},
            "receipt":receipt,"binding":self.accepted.binding,"incarnation":self.accepted.incarnation,
            "revision":self.accepted.revision,"published_revision":self.published,
            "delta_publish_failures":self.delta_publish_failures,
            "publication_pending":self.published != Some(self.accepted.revision),"recovering":self.recovering(),
            "restored_from_backup":self.restored(),"role":role,"authority":authority,"stale":stale,
            "consumers":[],"renderer_integration":"pending"}),
        )
    }
    /// Writes are the authority's. A mirror refuses them until S7 forwards
    /// them.
    fn writable(&self) -> Result<(), Value> {
        match &self.role {
            Role::Authority(_) => Ok(()),
            Role::Mirror { node } => Err(json!({"status":"authority_unreachable","node":node})),
        }
    }
    /// The values `request` would leave, through the registry's one write.
    fn patched(&self, request: &ApplyRequest) -> Result<registry::Values, Value> {
        if request.changes.len() + request.reset.len() > registry::MAX_BATCH {
            return Err(json!({"status":"validation_failed","message":"Batch limit exceeded"}));
        }
        import::check_names(request.changes.keys().chain(&request.reset))?;
        if request
            .changes
            .keys()
            .chain(&request.reset)
            .any(|path| path.starts_with(settings::import::PREFIX))
        {
            return Err(
                json!({"status":"validation_failed","message":"Import markers are written only by settingsd"}),
            );
        }
        // Retain old values for load/downgrade, but never acknowledge a dead
        // panel edit, including a targeted reset or null-valued change.
        if let Some(path) = request
            .changes
            .keys()
            .chain(request.reset.iter())
            .find(|path| registry::retired_panel_key(path))
        {
            return Err(json!({"status":"validation_failed", "diagnostics":[{
                "code":"retired_key", "path":path,
                "message":"Legacy top panel keys do not control the live panel; use scenes.enable, scenes.disable or scenes.move with name panel."
            }]}));
        }
        // Broad/global reset skips retired values, rather than submitting
        // them again or materialising defaults for keys that were absent.
        let global = request.reset.iter().any(|path| path == "*");
        let mut base = self.accepted.values.clone();
        if global {
            base.retain(|path, _| registry::retired_panel_key(path));
        }
        let resets: Vec<String> = request
            .reset
            .iter()
            .filter(|path| *path != "*")
            .cloned()
            .collect();
        let mut next = registry::apply(&base, &request.changes, &resets).map_err(diagnostics)?;
        for (path, value) in &self.accepted.values {
            if registry::retired_panel_key(path) || path.starts_with(settings::import::PREFIX) {
                next.insert(path.clone(), value.clone());
            }
        }
        let next = canonical(next);
        check_tune_storage(&next)?;
        Ok(next)
    }
    pub fn validate(&self, request: &ApplyRequest) -> Result<Value, Value> {
        self.target(&request.binding)?;
        self.writable()?;
        self.fence(request)?;
        if !valid_operation_id(&request.operation_id)
            || crate::store::internal_operation(&request.operation_id)
        {
            return Err(json!({"status":"validation_failed","path":"operation_id"}));
        }
        let mut candidate = self.accepted.clone();
        candidate.values = self.patched(request)?;
        let effective = resolve::values::resolve(&candidate.values, &candidate.embedded_source)
            .map_err(diagnostics)?;
        let accents = resolve::accents_of(&effective);
        let candidate_snapshot = snapshot(&candidate, effective).map_err(snapshot_error)?;
        // The would-be content of every topic the batch moves, as its topic
        // would carry it (§5.2): each prefix's values with defaults filled
        // and, for `appearance`, the resolved mode and accent. Compared by
        // content, so a `state.*` change also moves `appearance` and `look`.
        let resolved = settings::topics::Resolved {
            mode: settings::topics::resolved_mode(&candidate.values),
            accent: accents
                .get(settings::appearance::APPEARANCE_CONTEXT)
                .map(hex),
        };
        let mut touched = serde_json::Map::new();
        let mut moved = Vec::new();
        for (prefix, content) in settings::topics::contents(&candidate.values, &resolved) {
            let content = serde_json::to_value(content).unwrap_or(Value::Null);
            if self.board.content(prefix) != Some(&content) {
                moved.push(prefix);
                touched.insert(prefix.to_owned(), content);
            }
        }
        let look = settings::topics::look_content(
            &candidate.values,
            &resolved,
            &candidate_snapshot.source_digest,
        );
        let look = serde_json::to_value(look).unwrap_or(Value::Null);
        if self.board.content(crate::publication::LOOK) != Some(&look) {
            moved.push(crate::publication::LOOK);
        }
        Ok(
            json!({"status":"valid","incarnation":self.accepted.incarnation,"revision":self.accepted.revision,"source_digest":candidate_snapshot.source_digest,"effective":candidate_snapshot.effective,"values":touched,"moved":moved}),
        )
    }
    fn fence(&self, request: &ApplyRequest) -> Result<(), Value> {
        if request.expected_incarnation != self.accepted.incarnation
            || request.expected_revision != self.accepted.revision
        {
            Err(
                json!({"status":"conflict","incarnation":self.accepted.incarnation,"revision":self.accepted.revision}),
            )
        } else {
            Ok(())
        }
    }
    /// Serialized by the owning worker. Deduplication before revision fencing
    /// makes a lost reply retry retrieve its original receipt after later edits.
    pub fn apply(&mut self, request: ApplyRequest) -> Result<Value, Value> {
        self.apply_with_groups(request, import::GROUPS)
    }

    fn apply_with_groups(
        &mut self,
        request: ApplyRequest,
        groups: &[import::Group],
    ) -> Result<Value, Value> {
        self.target(&request.binding)?;
        self.writable()?;
        if self.recovering() {
            return Err(
                json!({"status":"outcome_unknown","message":"Recovery required before another mutation"}),
            );
        }
        if request.expected_incarnation != self.accepted.incarnation {
            return Err(
                json!({"status":"conflict","incarnation":self.accepted.incarnation,"revision":self.accepted.revision}),
            );
        }
        if !valid_operation_id(&request.operation_id)
            || crate::store::internal_operation(&request.operation_id)
        {
            return Err(json!({"status":"validation_failed","path":"operation_id"}));
        }
        let digest = request
            .digest()
            .map_err(|e| json!({"status":"validation_failed","message":e.to_string()}))?;
        if request
            .request_digest
            .as_ref()
            .is_some_and(|given| given != &digest)
        {
            return Err(
                json!({"status":"validation_failed","path":"request_digest","message":"Digest mismatch"}),
            );
        }
        if let Some(receipt) = self
            .accepted
            .receipts
            .iter()
            .find(|r| r.operation_id == request.operation_id)
        {
            if receipt.request_digest != digest {
                return Err(json!({"status":"operation_id_reused","receipt":receipt}));
            }
            return Ok(
                json!({"status":receipt.outcome,"receipt":receipt,"publication_pending":self.published != Some(self.accepted.revision),"replayed":true}),
            );
        }
        self.fence(&request)?;
        let mut values = self.patched(&request)?;
        import::record_claims(&self.accepted.values, &mut values, &request, groups)?;
        let (receipt, unchanged) =
            self.commit_values(values, Some((request.operation_id, digest)))?;
        Ok(
            json!({"status":if unchanged {Outcome::Unchanged} else {Outcome::Changed},"receipt":receipt,"publication_pending":self.published != Some(self.accepted.revision),"replayed":false}),
        )
    }

    fn commit_values(
        &mut self,
        values: registry::Values,
        operation: Option<(String, String)>,
    ) -> Result<(Option<Receipt>, bool), Value> {
        check_tune_storage(&values)?;
        let unchanged = values == self.accepted.values;
        let mut next = self.accepted.clone();
        if !unchanged {
            next.revision = Revision(
                next.revision
                    .0
                    .checked_add(1)
                    .ok_or_else(|| json!({"status":"revision_exhausted"}))?,
            );
            if touches_design(&self.accepted.values, &values) {
                next.design_revision = Revision(
                    next.design_revision
                        .0
                        .checked_add(1)
                        .ok_or_else(|| json!({"status":"revision_exhausted"}))?,
                );
            }
        }
        next.values = values;
        let (effective, accents) = if unchanged {
            (self.snapshot.effective.clone(), self.accents.clone())
        } else {
            let effective = resolve::values::resolve(&next.values, &next.embedded_source)
                .map_err(diagnostics)?;
            let accents = resolve::accents_of(&effective);
            (effective, accents)
        };
        let next_snapshot = snapshot(&next, effective).map_err(snapshot_error)?;
        next.effective_digest = settings::digest(&next_snapshot.effective)
            .map_err(|e| json!({"status":"validation_failed","message":e.to_string()}))?;
        next.effective_map = next_snapshot.effective.clone();
        let receipt = operation.map(|(operation_id, request_digest)| Receipt {
            operation_id,
            request_digest,
            incarnation: next.incarnation.clone(),
            revision: next.revision,
            outcome: if unchanged {
                Outcome::Unchanged
            } else {
                Outcome::Changed
            },
        });
        if let Some(receipt) = &receipt {
            next.receipts.push(receipt.clone());
            crate::store::trim_receipts(&mut next.receipts);
        }
        next.seal()
            .map_err(|e| json!({"status":"storage_failed","message":e.to_string()}))?;
        let Role::Authority(store) = &mut self.role else {
            return Err(json!({"status":"authority_unreachable"}));
        };
        // No-op receipts are sealed in memory and persist with the next real
        // commit. A restart before that may forget the operation id.
        if !unchanged && let Err(error) = store.commit(&self.accepted, &next) {
            return Err(
                json!({"status":if store.recovering {"outcome_unknown"} else {"storage_failed"},"message":error.to_string()}),
            );
        }
        self.stage_delta(&next, &next_snapshot, &accents);
        self.accepted = next;
        self.snapshot = next_snapshot;
        self.accents = accents;
        if !unchanged {
            self.stage();
        }
        Ok((receipt, unchanged))
    }
}
/// Whether a write changed the design's inputs (§2.2): a changed key whose
/// registry domains include paint, text or layout, a `tune.style` token by
/// the tunable's own domains. This covers format 4's `appearance` and
/// `apps` (the look, framing, density, per-app looks) and also the app
/// domains and `accessibility.text_scale`.
pub fn touches_design(before: &registry::Values, after: &registry::Values) -> bool {
    use registry::Domain::{Layout, Paint, Text};
    let design = |domain: &registry::Domain| matches!(domain, Paint | Text | Layout);
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .any(|path| {
            let tunable = path
                .strip_prefix("tune.")
                .and_then(registry::tunable)
                .is_some_and(|t| {
                    t.domains
                        .iter()
                        .filter_map(|name| registry::Domain::from_name(name))
                        .any(|d| design(&d))
                });
            tunable || registry::lookup(path).is_ok_and(|m| m.def.domains.iter().any(design))
        })
}
/// `#rrggbb`, as the topics carry a resolved accent.
fn hex(colour: &design::SrgbColour) -> String {
    colour.to_hex()[..7].to_ascii_lowercase()
}
fn check_tune_storage(values: &registry::Values) -> Result<(), Value> {
    if let Some(path) = crate::store::integer_tune(values) {
        let message = "The registry 13 reader cannot reopen this integer radius.";
        return Err(json!({
            "status":"validation_failed", "message":message,
            "diagnostics":[Diagnostic::new("incompatible_tune", path, message)],
            "hint":format!("Reset {path} and use appearance.roundness instead.")
        }));
    }
    Ok(())
}

fn diagnostics(errors: Vec<Diagnostic>) -> Value {
    if errors
        .iter()
        .any(|e| e.code == "unknown_tunable" && e.path.starts_with("tune.style."))
    {
        return json!({
            "status":"validation_failed", "diagnostics":errors,
            "message":"This style name cannot be saved in a registry 13 profile.",
            "hint":"Use a registry 13 name such as tune.style.icon_button, or leave the size at its default."
        });
    }
    json!({"status":"validation_failed","diagnostics":errors})
}

pub(crate) fn import_hint(mut error: Value) -> Value {
    if error["hint"]
        .as_str()
        .is_some_and(|hint| !hint.trim().is_empty())
    {
        return error;
    }
    let hint = match error["status"].as_str() {
        Some("wrong_target") => "Use the settings authority for the selected session binding",
        Some("authority_unreachable") => {
            "Retry once the authority is reachable, or query the marker"
        }
        Some("outcome_unknown" | "storage_failed") => {
            "Check settingsd recovery and query the marker before retrying"
        }
        Some("revision_exhausted") => "Ask the settingsd operator to check this profile",
        _ => error["message"]
            .as_str()
            .filter(|message| !message.trim().is_empty())
            .unwrap_or("Correct the request using the import diagnostics"),
    };
    error["hint"] = json!(hint);
    error
}
#[derive(Debug)]
struct SnapshotTooLarge {
    bytes: usize,
}
impl std::fmt::Display for SnapshotTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "snapshot {} bytes exceeds inline budget {}; native artifacts required",
            self.bytes, MAX_SNAPSHOT_BYTES
        )
    }
}
impl std::error::Error for SnapshotTooLarge {}
fn snapshot_error(error: anyhow::Error) -> Value {
    if let Some(limit) = error.downcast_ref::<SnapshotTooLarge>() {
        json!({"status":"snapshot_too_large","bytes":limit.bytes,"maximum":MAX_SNAPSHOT_BYTES,"message":error.to_string()})
    } else {
        json!({"status":"validation_failed","message":error.to_string()})
    }
}
/// The published snapshot. Its `desktop` is the format-4 projection of the
/// values ([`settings::migrate::reverse`]) for the consumers that still read
/// it; S7's schema 3 carries the values themselves.
pub(crate) fn snapshot(
    accepted: &Accepted,
    effective: std::collections::BTreeMap<String, Effective>,
) -> anyhow::Result<Snapshot> {
    let desktop = settings::migrate::reverse(&accepted.values).desktop;
    let source_digest = settings::source_digest(
        desktop
            .appearance
            .source
            .as_deref()
            .unwrap_or(&accepted.embedded_source),
    );
    let result = Snapshot {
        schema: SCHEMA,
        interpretation_revision: accepted.interpretation_revision,
        binding: accepted.binding.clone(),
        incarnation: accepted.incarnation.clone(),
        revision: accepted.revision,
        design_revision: accepted.design_revision,
        source_digest,
        desktop,
        effective,
        values: Default::default(),
    };
    let bytes = result.encoded_len()?;
    if bytes > MAX_SNAPSHOT_BYTES {
        return Err(SnapshotTooLarge { bytes }.into());
    }
    // The schema 3 snapshot is published, and native consumers hold its
    // encoding to the budget plus its bounded overhead and the snapshot it
    // expands to (with its values) to the budget: refuse what they would
    // refuse, measured on the real encodings.
    let encoded = settings::compact::encode_values(&result, &accepted.values)?;
    let wire = serde_json::to_vec(&encoded)?.len();
    if wire > MAX_SNAPSHOT_BYTES + settings::compact::MAX_OVERHEAD_BYTES {
        return Err(SnapshotTooLarge { bytes: wire }.into());
    }
    let expanded = Snapshot {
        values: accepted.values.clone(),
        ..result.clone()
    }
    .encoded_len()?;
    if expanded > MAX_SNAPSHOT_BYTES {
        return Err(SnapshotTooLarge { bytes: expanded }.into());
    }
    Ok(result)
}
