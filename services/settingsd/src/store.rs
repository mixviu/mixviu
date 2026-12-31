// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Exactly one profile writer. Accepted state and receipts share one synced
//! replacement. Invalid candidates never occupy the accepted path.
use crate::format4::Record;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use settings::registry::{self, Values};
use settings::*;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[path = "status.rs"]
pub mod status;

/// The sealed profile's format.
///
/// History: formats 1 to 4 held the typed [`Desktop`] record and are
/// described in [`crate::format4`]. 5 holds key space v2's sparse
/// [`Values`], registry-validated and never at their defaults. Format 6 adds
/// sealed registry and interpretation versions and the effective map. A record of
/// an older format is verified against its own seal, then migrated on open
/// ([`crate::migration`]), with the old record kept beside it.
pub const FORMAT: u32 = 6;
/// PR A's shipped gold SHA must replace this marker before revision 2 ships.
pub const BRIDGE_RELEASE: &str =
    "PR #361 revision-1 bridge (gold SHA pending; docs/settings-transitions.md)";
pub(crate) fn legacy_fence(format: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        format > 5 || crate::design_transition::revision() <= 1,
        "store format {format} requires bridge release {BRIDGE_RELEASE}; open it there before upgrading"
    );
    Ok(())
}
fn registry_two() -> u32 {
    2
}
fn supported_interpretation(revision: u32) -> anyhow::Result<()> {
    let current = crate::design_transition::revision();
    anyhow::ensure!(
        revision <= current,
        "accepted interpretation revision {revision} is newer than supported current interpretation revision {current}"
    );
    anyhow::ensure!(
        revision > 0,
        "accepted interpretation revision 0 is missing or invalid"
    );
    Ok(())
}
fn format_one() -> u32 {
    1
}

pub(crate) const PRIMARY: &str = "desktop.conf.mix";
pub(crate) const BACKUP: &str = "desktop.previous.conf.mix";
pub(crate) const LOCK: &str = "writer.lock";

fn header_fence(text: &str) -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct Header {
        #[serde(default = "format_one")]
        format: u32,
        #[serde(default = "registry_two")]
        registry_version: u32,
        #[serde(default)]
        interpretation_revision: u32,
    }
    let Ok(h) = strict::from_str::<Header>(text) else {
        return Ok(());
    };
    legacy_fence(h.format)?;
    anyhow::ensure!(
        h.format <= FORMAT,
        "accepted format {} is newer than {FORMAT}",
        h.format
    );
    anyhow::ensure!(
        h.registry_version <= registry::REGISTRY_VERSION,
        "accepted registry {} is newer than supported registry {}",
        h.registry_version,
        registry::REGISTRY_VERSION
    );
    if h.format == FORMAT {
        supported_interpretation(h.interpretation_revision)?;
    }
    Ok(())
}

pub(crate) const MAX_STORE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accepted {
    pub schema: u32,
    /// The sealed record's format ([`FORMAT`]).
    pub format: u32,
    #[serde(default = "registry_two")]
    pub registry_version: u32,
    #[serde(default)]
    pub interpretation_revision: u32,
    #[serde(default)]
    pub effective_map: std::collections::BTreeMap<String, Effective>,
    pub binding: Binding,
    pub incarnation: String,
    pub revision: Revision,
    pub design_revision: Revision,
    /// The authored values, in [`canonical`] form.
    pub values: Values,
    pub embedded_source: String,
    pub effective_digest: String,
    pub receipts: Vec<Receipt>,
    pub content_digest: String,
}
// Legacy records can be rebound or exported, but must retain their shipped
// wire shape. No serializer may leak format-6 evidence into format 5.
impl Serialize for Accepted {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("schema", &self.schema)?;
        map.serialize_entry("format", &self.format)?;
        if self.format >= FORMAT {
            map.serialize_entry("registry_version", &self.registry_version)?;
            map.serialize_entry("interpretation_revision", &self.interpretation_revision)?;
            map.serialize_entry("effective_map", &self.effective_map)?;
        }
        map.serialize_entry("binding", &self.binding)?;
        map.serialize_entry("incarnation", &self.incarnation)?;
        map.serialize_entry("revision", &self.revision)?;
        map.serialize_entry("design_revision", &self.design_revision)?;
        map.serialize_entry("values", &self.values)?;
        map.serialize_entry("embedded_source", &self.embedded_source)?;
        map.serialize_entry("effective_digest", &self.effective_digest)?;
        map.serialize_entry("receipts", &self.receipts)?;
        map.serialize_entry("content_digest", &self.content_digest)?;
        map.end()
    }
}
impl Accepted {
    /// A first record: revision 1, no receipts, the shipped default source.
    pub fn initial(binding: Binding, values: Values) -> anyhow::Result<Self> {
        let mut accepted = Self {
            schema: SCHEMA,
            format: FORMAT,
            registry_version: registry::REGISTRY_VERSION,
            interpretation_revision: crate::design_transition::revision(),
            effective_map: Default::default(),
            binding,
            incarnation: uuid::Uuid::now_v7().to_string(),
            revision: Revision(1),
            design_revision: Revision(1),
            values: registry::apply(&Values::new(), &canonical(values), &[])
                .map_err(|e| anyhow::anyhow!("invalid initial values: {e:?}"))?,
            embedded_source: settings::EMBEDDED_DEFAULT_SOURCE.into(),
            effective_digest: String::new(),
            receipts: Vec::new(),
            content_digest: String::new(),
        };
        let (effective, _) = accepted.resolve()?;
        accepted.effective_digest = settings::digest(&effective)?;
        accepted.effective_map = effective;
        accepted.seal()?;
        Ok(accepted)
    }
    fn digest(&self) -> anyhow::Result<String> {
        let legacy = (
            (
                &self.schema,
                &self.binding,
                &self.incarnation,
                &self.revision,
                &self.design_revision,
                &self.values,
                &self.embedded_source,
                &self.effective_digest,
                &self.receipts,
            ),
            self.format,
        );
        Ok(if self.format == 5 {
            settings::digest(&legacy)?
        } else {
            settings::digest(&(
                legacy,
                self.registry_version,
                self.interpretation_revision,
                &self.effective_map,
            ))?
        })
    }
    pub fn seal(&mut self) -> anyhow::Result<()> {
        if self.format == FORMAT
            && let Some(path) = integer_tune(&self.values)
        {
            anyhow::bail!("Registry 13 cannot reopen a sealed integer radius at {path}");
        }
        self.content_digest = self.digest()?;
        Ok(())
    }
    /// The values resolved with the pinned source, unchecked against the seal.
    pub fn resolve(
        &self,
    ) -> anyhow::Result<(std::collections::BTreeMap<String, Effective>, Accents)> {
        let effective = if self.registry_version < registry::REGISTRY_VERSION {
            let table = registry::transitions::declared();
            let steps = registry::transitions::chain(
                self.registry_version,
                registry::REGISTRY_VERSION,
                &table,
            )
            .map_err(anyhow::Error::msg)?;
            let historical = registry::transitions::historical(&self.values, &steps);
            // The frozen compiler belongs to records before the registry-7
            // theming cutover. Later default transitions keep the current
            // compiler while reconstructing their previous registry inputs.
            if self.registry_version < 7 {
                crate::design_transition::compile_historical(&historical, &self.embedded_source)
            } else {
                crate::design_transition::compile(&historical, &self.embedded_source)
            }
        } else {
            registry::validate(&self.values)
                .map_err(|e| anyhow::anyhow!("invalid accepted values: {e:?}"))?;
            crate::design_transition::compile(&self.values, &self.embedded_source)
        }
        .map_err(|e| anyhow::anyhow!("accepted interpretation unsupported: {e:?}"))?;
        let accents = resolve::accents_of(&effective);
        Ok((effective, accents))
    }
    pub fn effective(&self) -> anyhow::Result<std::collections::BTreeMap<String, Effective>> {
        self.interpretation().map(|(effective, _)| effective)
    }
    /// The sealed effective values and, beside them, the in-memory accent per
    /// context. The accents are not sealed: they are re-derived here from the
    /// same compiled design the seal checks.
    pub fn interpretation(
        &self,
    ) -> anyhow::Result<(std::collections::BTreeMap<String, Effective>, Accents)> {
        self.check_content(&self.binding)?;
        self.interpretation_after_content()
    }
    pub(crate) fn interpretation_after_content(
        &self,
    ) -> anyhow::Result<(std::collections::BTreeMap<String, Effective>, Accents)> {
        self.check_interpretation_fields()?;
        let (effective, accents) = self.resolve()?;
        anyhow::ensure!(
            self.effective_digest == settings::digest(&effective)?,
            "accepted interpretation changed (stored interpretation revision {}, current {}); explicit migration required",
            self.interpretation_revision,
            crate::design_transition::revision()
        );
        Ok((effective, accents))
    }
    fn check_interpretation_fields(&self) -> anyhow::Result<()> {
        self.check_stored_fields()?;
        if self.format >= 6 {
            anyhow::ensure!(
                self.interpretation_revision == crate::design_transition::revision(),
                "accepted interpretation revision {} differs from current interpretation revision {}; explicit migration required",
                self.interpretation_revision,
                crate::design_transition::revision()
            );
        }
        Ok(())
    }
    pub fn check(&self, binding: &Binding) -> anyhow::Result<()> {
        self.check_content(binding)?;
        self.check_interpretation_fields()
    }
    /// Verify the old sealed output without recompiling it under a new design.
    pub(crate) fn check_stored(&self, binding: &Binding) -> anyhow::Result<()> {
        self.check_content(binding)?;
        self.check_stored_fields()
    }
    pub(crate) fn check_stored_fields(&self) -> anyhow::Result<()> {
        legacy_fence(self.format)?;
        if self.format == FORMAT {
            supported_interpretation(self.interpretation_revision)?;
            anyhow::ensure!(
                self.effective_digest == settings::digest(&self.effective_map)?,
                "accepted stored effective map digest mismatch"
            );
        }
        Ok(())
    }
    fn check_content(&self, binding: &Binding) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.registry_version <= registry::REGISTRY_VERSION,
            "accepted registry {} is newer than supported registry {}",
            self.registry_version,
            registry::REGISTRY_VERSION
        );
        anyhow::ensure!(
            self.format != 5 || self.registry_version == 2,
            "format 5 requires registry 2"
        );
        anyhow::ensure!(self.schema == SCHEMA, "unsupported accepted schema");
        anyhow::ensure!(
            self.format == 5 || self.format == FORMAT,
            "accepted format {} is not {FORMAT}",
            self.format
        );
        anyhow::ensure!(&self.binding == binding, "wrong stored authority binding");
        anyhow::ensure!(
            self.embedded_source.len() <= MAX_SOURCE_BYTES,
            "pinned source limit exceeded"
        );
        anyhow::ensure!(
            self.content_digest == self.digest()?,
            "accepted content digest mismatch"
        );
        check_lineage(
            binding,
            &self.incarnation,
            self.revision,
            self.design_revision,
            &self.receipts,
        )
    }
}

/// The identity rules every sealed record keeps: binding, incarnation,
/// revisions and receipt history.
pub(crate) fn check_lineage(
    binding: &Binding,
    incarnation: &str,
    revision: Revision,
    design_revision: Revision,
    receipts: &[Receipt],
) -> anyhow::Result<()> {
    binding.validate().map_err(|e| anyhow::anyhow!(e.message))?;
    anyhow::ensure!(
        uuid::Uuid::parse_str(incarnation).is_ok(),
        "invalid store incarnation"
    );
    anyhow::ensure!(
        revision.0 > 0 && design_revision.0 > 0 && design_revision <= revision,
        "invalid accepted revision"
    );
    // Internal receipts are deliberately unbounded on read, apart from file size.
    // Producers trim history; reads must tolerate older evidence.
    anyhow::ensure!(
        receipts
            .iter()
            .filter(|r| !protected_receipt(&r.operation_id))
            .count()
            <= MAX_RECEIPTS,
        "receipt limit exceeded"
    );
    let mut ids = std::collections::BTreeSet::new();
    for receipt in receipts {
        anyhow::ensure!(
            receipt.incarnation == incarnation
                && receipt.revision <= revision
                && receipt.revision.0 > 0,
            "receipt lineage mismatch"
        );
        anyhow::ensure!(
            valid_operation_id(&receipt.operation_id) && ids.insert(&receipt.operation_id),
            "invalid or duplicate receipt identity"
        );
        anyhow::ensure!(
            receipt.request_digest.len() == 64
                && receipt
                    .request_digest
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit()),
            "invalid receipt digest"
        );
    }
    Ok(())
}
pub fn valid_operation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
pub(crate) fn internal_operation(id: &str) -> bool {
    id.starts_with("design-") || id.starts_with("registry-") || id.starts_with("format-")
}
fn protected_receipt(id: &str) -> bool {
    // Legacy ids have no kind tag and may belong to users. Retain either
    // interpretation; only two ambiguous ids gain this conservative exemption.
    internal_operation(id) || matches!(id, "migrate-v2" | "downgrade-4")
}
pub(crate) fn receipt_id(prefix: &str, receipts: &[Receipt]) -> String {
    (0..=receipts.len())
        .map(|n| {
            if n == 0 {
                prefix.into()
            } else {
                format!("{prefix}-{n}")
            }
        })
        .find(|id| !receipts.iter().any(|r| r.operation_id == *id))
        .unwrap()
}
/// Migration history is recent evidence; immutable sidecars retain older cycles.
pub(crate) const MAX_MIGRATION_RECEIPTS: usize = 32;
pub(crate) fn trim_receipts(receipts: &mut Vec<Receipt>) {
    while receipts
        .iter()
        .filter(|r| internal_operation(&r.operation_id))
        .count()
        > MAX_MIGRATION_RECEIPTS
    {
        let index = receipts
            .iter()
            .position(|r| internal_operation(&r.operation_id))
            .unwrap();
        receipts.remove(index);
    }
    while receipts
        .iter()
        .filter(|r| !protected_receipt(&r.operation_id))
        .count()
        > MAX_RECEIPTS
    {
        let index = receipts
            .iter()
            .position(|r| !protected_receipt(&r.operation_id))
            .unwrap();
        receipts.remove(index);
    }
}

/// Values in the one form the seal covers. Strict data has a single number
/// type, so a stored `40` reads back as `40.0`: every value is put back in
/// the registry's own normal form (whole numbers for `int` keys, floats for
/// `number` keys), and the app-domain leaves, which the registry keeps as
/// given, have their whole numbers made integers. Applied to every record
/// before it is sealed and after it is read, so the digest survives the
/// round trip. A value the registry refuses is kept as it is, for
/// validation to refuse.
pub fn canonical(values: Values) -> Values {
    values
        .into_iter()
        .map(|(path, value)| {
            if !has_number(&value) {
                return (path, value);
            }
            // Strict-data numbers must regain their historical wire type
            // before checking an older seal, even after the key is retired.
            if path == "appearance.frosted.thickness" {
                return (path, integral(value));
            }
            if path == "appearance.frosted.opacity" {
                let value = value
                    .as_f64()
                    .map_or(value.clone(), |n| serde_json::json!(n));
                return (path, value);
            }
            let domain = registry::lookup(&path)
                .is_ok_and(|m| matches!(m.def.kind, registry::Kind::AppDomain));
            let value = if domain {
                integral(value)
            } else {
                registry::stored_value(&path, &value).unwrap_or(value)
            };
            (path, value)
        })
        .collect()
}
fn has_number(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::Array(items) => items.iter().any(has_number),
        Value::Object(map) => map.values().any(has_number),
        _ => false,
    }
}
/// `value` with every whole float, at any depth, an integer.
pub fn integral(value: Value) -> Value {
    match value {
        Value::Number(n) if n.is_f64() => match n.as_f64() {
            Some(f) if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 => {
                if f < 0.0 {
                    Value::from(f as i64)
                } else {
                    Value::from(f as u64)
                }
            }
            _ => Value::Number(n),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(integral).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, integral(v))).collect())
        }
        other => other,
    }
}

/// A stored record's identity, whatever its format.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Identity {
    pub format: u32,
    pub binding: Binding,
    pub incarnation: String,
    pub revision: Revision,
}

/// A sealed record as stored: format 6, or an older one still to migrate.
#[allow(clippy::large_enum_variant, reason = "one record, read once per open")]
pub enum Stored {
    Current(Accepted),
    Format4(Box<Record>),
}
impl Stored {
    fn needs_migration(&self) -> bool {
        match self {
            Self::Current(record) => {
                record.format != FORMAT
                    || record.registry_version != registry::REGISTRY_VERSION
                    || record.interpretation_revision != crate::design_transition::revision()
            }
            Self::Format4(_) => true,
        }
    }
    /// The record in `text`, by the format its header names. Nothing is
    /// verified. Body parsing errors precede the legacy fence; callers needing
    /// header-first refusal (open) run their header fence separately.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let record = Self::parse_record(text)?;
        legacy_fence(record.format())?;
        Ok(record)
    }
    fn parse_record(text: &str) -> anyhow::Result<Self> {
        #[derive(Deserialize)]
        struct Header {
            #[serde(default = "one")]
            format: u32,
        }
        fn one() -> u32 {
            1
        }
        let header: Header = strict::from_str(text)?;
        anyhow::ensure!(
            header.format <= FORMAT,
            "accepted format {} is newer than {FORMAT}",
            header.format
        );
        Ok(if header.format >= 5 {
            Self::Current(strict::from_str::<Accepted>(text)?.canonical())
        } else {
            Self::Format4(Box::new(strict::from_str(text)?))
        })
    }
    pub fn check(&self, binding: &Binding) -> anyhow::Result<()> {
        match self {
            Self::Current(record) => record.check_stored(binding),
            Self::Format4(record) => record.check(binding),
        }
    }
    pub fn format(&self) -> u32 {
        match self {
            Self::Current(record) => record.format,
            Self::Format4(record) => record.format,
        }
    }
    /// The record's identity as stored, in its own format.
    pub fn identity(&self) -> Identity {
        let (binding, incarnation, revision) = match self {
            Self::Current(r) => (&r.binding, &r.incarnation, r.revision),
            Self::Format4(r) => (&r.binding, &r.incarnation, r.revision),
        };
        Identity {
            format: self.format(),
            binding: binding.clone(),
            incarnation: incarnation.clone(),
            revision,
        }
    }
    /// The verified record as this build serves it: a format-4 record is
    /// upgraded and migrated in memory. `text` is the record as stored,
    /// whose digest the migration receipt carries.
    pub fn servable(self, text: &str) -> anyhow::Result<Accepted> {
        let accepted = match self {
            Self::Current(record) => crate::registry_migration::plan(record, text)?.0,
            Self::Format4(record) => crate::migration::plan(*record, text)?.accepted,
        };
        accepted.effective()?;
        Ok(accepted)
    }
    fn rebound(self, to: &Binding) -> anyhow::Result<Vec<u8>> {
        match self {
            Self::Current(mut record) => {
                record.binding = to.clone();
                record.seal()?;
                record.check(to)?;
                encode(&record)
            }
            Self::Format4(mut record) => {
                record.binding = to.clone();
                record.seal()?;
                record.check(to)?;
                encode(&record)
            }
        }
    }
}
impl Accepted {
    fn canonical(mut self) -> Self {
        self.values = canonical(std::mem::take(&mut self.values));
        // Recover an existing integer radius in both copies covered by the seal.
        for effective in self.effective_map.values_mut() {
            for (name, value) in &mut effective.tune {
                if name.starts_with("style.")
                    && let Ok(normal) = registry::stored_value(&format!("tune.{name}"), value)
                {
                    *value = normal;
                }
            }
        }
        self
    }
}

// Strict data reads untyped numbers as floats. The registry 13 reader
// restores integer radii in authored values alone, leaving the effective
// map with a different digest. Never write a primary it would roll back.
pub(crate) fn integer_tune(values: &Values) -> Option<&str> {
    values.iter().find_map(|(path, value)| {
        (path.starts_with("tune.style.") && value.is_i64()).then_some(path.as_str())
    })
}

pub struct Store {
    root: PathBuf,
    directory: File,
    writer_lock: File,
    pub recovering: bool,
    pub restored: bool,
    /// This open migrated an older record to the current format.
    pub migrated: bool,
}

impl Drop for Store {
    fn drop(&mut self) {
        // flock belongs to the open file description, which fork inherits.
        // O_CLOEXEC only closes a child's copy at exec: closing ours alone
        // can leave the writer held by an unrelated child paused before exec.
        // Unlock synchronously while we still own the descriptor.
        unsafe {
            // Explicit unlock is essential while a forked child holds the fd.
            // Discard the result: Drop cannot act on failure and must not panic.
            libc::flock(self.writer_lock.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// The profile directory, opened without following a link, which must be
/// owned by this user and not writable by others.
pub(crate) fn open_directory(root: &Path) -> anyhow::Result<File> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)?;
    let metadata = directory.metadata()?;
    anyhow::ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "profile root must be an owned directory not writable by others"
    );
    Ok(directory)
}
/// Create `root` and its missing ancestors, owner-only, syncing each new
/// entry in its parent, outermost first.
pub(crate) fn create_directory(root: &Path) -> anyhow::Result<()> {
    let mut missing = Vec::new();
    let mut cursor = root;
    while !cursor.exists() {
        missing.push(cursor.to_path_buf());
        cursor = cursor
            .parent()
            .ok_or_else(|| anyhow::anyhow!("profile root has no existing ancestor"))?;
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    for created in missing.iter().rev() {
        File::open(
            created
                .parent()
                .ok_or_else(|| anyhow::anyhow!("missing parent"))?,
        )?
        .sync_all()?;
    }
    Ok(())
}
impl Store {
    pub(crate) fn lock(root: &Path, create: bool) -> anyhow::Result<Self> {
        if create {
            create_directory(root)?;
        }
        let directory = open_directory(root)?;
        let lock = open_in(&directory, LOCK, libc::O_RDWR | libc::O_CREAT)?;
        let lock_meta = lock.metadata()?;
        anyhow::ensure!(
            lock_meta.is_file() && lock_meta.uid() == unsafe { libc::geteuid() },
            "writer lock must be an owned regular file"
        );
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            anyhow::bail!(
                "profile already has an active writer: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(Self {
            root: root.into(),
            directory,
            writer_lock: lock,
            recovering: false,
            restored: false,
            migrated: false,
        })
    }
    pub fn create(
        root: &Path,
        binding: Binding,
        values: Values,
    ) -> anyhow::Result<(Self, Accepted)> {
        let store = Self::lock(root, true)?;
        Self::initialise(store, binding, values)
    }
    /// Session provisioning is idempotent only for a valid existing primary.
    /// A retained lock inode is evidence of an established or interrupted
    /// profile: never recreate its missing primary, even without a backup.
    pub fn seed(
        root: &Path,
        binding: Binding,
        allow_create: bool,
    ) -> anyhow::Result<(Self, Accepted)> {
        // Automatic startup cannot distinguish first install from a whole lost
        // directory/mount. Only an explicit installer operation permits creation.
        if !allow_create {
            return Self::open(root, &binding);
        }
        if root.try_exists()? {
            if std::fs::symlink_metadata(root.join(PRIMARY)).is_ok() {
                Self::prelock_fence(root)?;
            }
            // An empty directory pre-provisioned for the account is allowed.
            // Once writer.lock exists, only explicit init can recover an
            // interrupted first creation; normal seed cannot erase history.
            if std::fs::symlink_metadata(root.join(LOCK)).is_ok() {
                return Self::open(root, &binding);
            }
        }
        Self::create(root, binding, Values::new())
    }
    fn initialise(
        store: Self,
        binding: Binding,
        values: Values,
    ) -> anyhow::Result<(Self, Accepted)> {
        anyhow::ensure!(
            !store.path().exists() && !store.backup().exists(),
            "profile already initialised; initialise never overwrites accepted/backup data"
        );
        // Retire is final: a fresh profile never starts beside retired history.
        let retired = std::fs::read_dir(&store.root)?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .find(|name| name.contains(".retired-"));
        if let Some(name) = retired {
            anyhow::bail!("profile root holds retired history ({name}); retire is final");
        }
        let accepted = Accepted::initial(binding, values)
            .map_err(|e| anyhow::anyhow!("invalid initial desktop: {e}"))?;
        accepted.check(&accepted.binding)?;
        crate::authority::snapshot(&accepted, accepted.effective()?)?;
        store.replace(PRIMARY, &encode(&accepted)?)?;
        Ok((store, accepted))
    }
    pub fn open(root: &Path, binding: &Binding) -> anyhow::Result<(Self, Accepted)> {
        // Refuse known unsupported headers before even creating writer.lock.
        Self::prelock_fence(root)?;
        let mut store = Self::lock(root, false)?;
        store.check_root()?;
        // Loss/unmount of an established primary must be visible even when an
        // old backup exists. Corrupt present documents have the recovery path.
        let primary = open_in(&store.directory, PRIMARY, libc::O_RDONLY).map_err(|e| {
            anyhow::anyhow!(
                "accepted primary unavailable (lost or unreadable); explicit recovery required: {e}"
            )
        })?;
        let bytes = read_bytes(primary)?;
        let text = std::str::from_utf8(&bytes);
        #[derive(Deserialize)]
        struct Header {
            schema: u32,
            binding: Binding,
            #[serde(default)]
            format: Option<u32>,
            #[serde(default = "registry_two")]
            registry_version: u32,
            #[serde(default)]
            interpretation_revision: u32,
        }
        if let Ok(text) = text
            && let Ok(header) = strict::from_str::<Header>(text)
        {
            legacy_fence(header.format.unwrap_or(1))?;
            if header.schema != SCHEMA || &header.binding != binding {
                anyhow::bail!("unsupported schema or wrong stored binding");
            }
            anyhow::ensure!(
                header.registry_version <= registry::REGISTRY_VERSION,
                "accepted registry {} is newer than supported registry {}",
                header.registry_version,
                registry::REGISTRY_VERSION
            );
            // A newer record is a binary to upgrade, never a backup to restore.
            if let Some(format) = header.format
                && format > FORMAT
            {
                anyhow::bail!("accepted format {format} is newer than {FORMAT}");
            }
            if header.format == Some(FORMAT) {
                supported_interpretation(header.interpretation_revision)?;
            }
        }
        // Header and full record use the exact same bounded bytes. A second
        // read cannot miss a version fence after transient I/O.
        match text
            .map_err(anyhow::Error::from)
            .and_then(Stored::parse)
            .and_then(|data| {
                match &data {
                    Stored::Current(record) => record.check_content(binding)?,
                    Stored::Format4(record) => record.check(binding)?,
                }
                Ok(data)
            }) {
            Ok(Stored::Current(data)) => {
                // An intact accepted document may require a newer compiler or
                // migration. Semantic refusal must preserve it, not roll back.
                let old = data.format != FORMAT
                    || data.registry_version != registry::REGISTRY_VERSION
                    || data.interpretation_revision != crate::design_transition::revision();
                let data = if old {
                    let data = crate::registry_migration::on_open(
                        &store,
                        data,
                        text.expect("parsed text"),
                    )?;
                    store.migrated = true;
                    data
                } else {
                    data.interpretation_after_content()?;
                    store.migrate_backup(binding)?;
                    data
                };
                Ok((store, data))
            }
            Ok(Stored::Format4(record)) => {
                let text = text.expect("parsed from text");
                let data = crate::migration::on_open(&store, binding, *record, text)?;
                store.migrated = true;
                Ok((store, data))
            }
            Err(primary_error) => {
                if primary_error.downcast_ref::<std::io::Error>().is_some()
                    || primary_error
                        .downcast_ref::<strict::Error>()
                        .is_some_and(|e| {
                            e.kind() == strict::ErrorKind::Deserialize
                                || e.kind() == strict::ErrorKind::Io
                        })
                {
                    // Shape/version changes and I/O faults require diagnosis;
                    // only malformed syntax/integrity enters automatic restore.
                    return Err(primary_error);
                }
                let backup = open_in(&store.directory, BACKUP, libc::O_RDONLY)
                    .and_then(read_bytes)
                    .and_then(|bytes| Ok(String::from_utf8(bytes)?))
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "accepted store unavailable ({primary_error}); backup unavailable ({e})"
                        )
                    })?;
                let previous = Stored::parse(&backup).map_err(|e| {
                    anyhow::anyhow!(
                        "accepted store unavailable ({primary_error}); backup unavailable ({e})"
                    )
                })?;
                previous.check(binding)?;
                let migrated = previous.needs_migration();
                let mut previous = store.prepare_backup(previous, &backup)?;
                store.migrated = migrated;
                // Preserve user/corrupt evidence before replacing anything.
                store.check_root()?;
                let corrupt = format!("corrupt-{}.conf.mix", uuid::Uuid::now_v7());
                // Preserve the complete corrupt inode before replacement. A
                // hard link leaves the primary present across every crash cut;
                // rename-away would create an unrecoverable missing-store gap.
                store.link(PRIMARY, &corrupt)?;
                previous.incarnation = uuid::Uuid::now_v7().to_string();
                previous.receipts.clear();
                previous.seal()?;
                crate::registry_migration::preflight(&previous)?;
                store.replace(PRIMARY, &encode(&previous)?)?;
                store.restored = true;
                Ok((store, previous))
            }
        }
    }
    /// Move an established profile to a renamed instance (the machine was
    /// renamed, and the instance is its hostname). The primary, and the backup
    /// when present, must each verify as stored under `from`; each is then
    /// re-sealed under `to`, backup first, through the atomic replacement
    /// path. Nothing else changes: format, incarnation, revisions and
    /// receipts stay, so a format-4 profile is rebound as format 4 and
    /// migrates on its next open. The writer lock keeps a serving settingsd
    /// out. A document already under `to` is left as it is, so a run
    /// interrupted between the two writes (backup under `to`, primary under
    /// `from`) is finished by running it again. The primary must also be one
    /// this build serves. Returns the stored primary's identity, as written.
    pub fn rebind(root: &Path, from: &Binding, to: Binding) -> anyhow::Result<(Identity, bool)> {
        Self::prelock_fence(root)?;
        to.validate().map_err(|e| anyhow::anyhow!(e.message))?;
        anyhow::ensure!(from != &to, "rebind needs a different binding");
        let store = Self::lock(root, false)?;
        store.check_root()?;
        // Some(record) when it needs re-sealing; None when already under `to`.
        let pending =
            |name: &str, text: &str| -> anyhow::Result<Option<(Vec<u8>, Option<Value>)>> {
                let record = Stored::parse(text).map_err(|e| anyhow::anyhow!("{name}: {e}"))?;
                let old_design = matches!(&record, Stored::Current(r) if r.format == FORMAT
                && r.interpretation_revision < crate::design_transition::revision());
                if record.check(&to).is_ok() && !old_design {
                    return Ok(None);
                }
                record
                    .check(&to)
                    .or_else(|_| record.check(from))
                    .map_err(|e| anyhow::anyhow!("{name}: {e}"))?;
                if old_design {
                    let Stored::Current(record) = record else {
                        unreachable!()
                    };
                    let (record, report) = crate::registry_migration::plan(record, text)?;
                    Ok(Some((Stored::Current(record).rebound(&to)?, Some(report))))
                } else {
                    Stored::parse(text)?.servable(text)?;
                    Ok(Some((record.rebound(&to)?, None)))
                }
            };
        let primary = store
            .read_text(PRIMARY)
            .map_err(|e| anyhow::anyhow!("{PRIMARY}: {e}"))?;
        // Refuse what serve would refuse, before anything is written.
        Stored::parse(&primary)
            .and_then(|record| record.servable(&primary))
            .map_err(|e| anyhow::anyhow!("{PRIMARY}: {e}"))?;
        let primary_pending = pending(PRIMARY, &primary)?;
        let backup_text = match store.read_text(BACKUP) {
            Ok(text) => Some(text),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(e) => return Err(anyhow::anyhow!("{BACKUP}: {e}")),
        };
        let backup_pending = backup_text
            .as_deref()
            .map(|text| pending(BACKUP, text))
            .transpose()?
            .flatten();
        let changed = primary_pending.is_some() || backup_pending.is_some();
        // Both outputs and reports have preflighted before the first write.
        for (name, text, prepared) in [
            (PRIMARY, primary.as_str(), &primary_pending),
            (
                BACKUP,
                backup_text.as_deref().unwrap_or(""),
                &backup_pending,
            ),
        ] {
            if let Some((_, Some(report))) = prepared {
                let Stored::Current(original) = Stored::parse(text)? else {
                    unreachable!()
                };
                crate::registry_migration::preserve_with(
                    &store,
                    &original,
                    text,
                    report,
                    name,
                    &mut || Ok(()),
                )?;
            }
        }
        if let Some((bytes, _)) = backup_pending {
            store.replace(BACKUP, &bytes)?;
        }
        if let Some((bytes, _)) = primary_pending {
            store.replace(PRIMARY, &bytes)?;
        }
        store.check_root()?;
        let mut identity = Stored::parse(&store.read_text(PRIMARY)?)?.identity();
        identity.binding = to;
        Ok((identity, changed))
    }
    /// Set aside a profile this node no longer serves (design §8 M1): every
    /// profile document becomes `<name>.retired-<instance>`, the primary
    /// last, and the writer lock stays, so nothing recreates a profile over
    /// the retired history. The primary must verify under `binding`, in
    /// format 4 or 5 (it need not resolve in this build). A run interrupted
    /// part way is finished by running it again; a retired name already in
    /// use is refused, never overwritten.
    pub fn retire(root: &Path, binding: &Binding) -> anyhow::Result<Vec<String>> {
        binding.validate().map_err(|e| anyhow::anyhow!(e.message))?;
        let store = Self::lock(root, false)?;
        store.check_root()?;
        let suffix = format!(".retired-{}", binding.instance);
        let retired = |name: &str| format!("{name}{suffix}");
        let resumed = store.exists(&retired(PRIMARY))?;
        match store.read_text(PRIMARY) {
            Ok(text) => Stored::parse(&text)
                .and_then(|record| record.check(binding))
                .map_err(|e| anyhow::anyhow!("{PRIMARY}: {e}"))?,
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    && resumed => {}
            Err(e) => return Err(anyhow::anyhow!("{PRIMARY}: {e}")),
        }
        let mut names: Vec<String> = std::fs::read_dir(&store.root)?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| {
                name != LOCK
                    && name != PRIMARY
                    && name != crate::mirror::CACHE
                    && !name.contains(".retired-")
                    && (name.ends_with(".conf.mix") || name.ends_with(".mx"))
            })
            .collect();
        names.sort();
        if store.exists(PRIMARY)? {
            names.push(PRIMARY.into());
        }
        for name in &names {
            let to = retired(name);
            anyhow::ensure!(
                !store.exists(&to)?,
                "{to} already exists; retire never overwrites"
            );
            store.check_root()?;
            std::fs::rename(store.root.join(name), store.root.join(&to))?;
            store.directory.sync_all()?;
        }
        Ok(names.into_iter().map(|name| retired(&name)).collect())
    }
    /// Migrate the backup in place when it is an intact older record (its
    /// seal verified as stored); leave a current, absent or unreadable one
    /// for the next commit to replace. A future-format backup is also left in
    /// place silently: it cannot be parsed by this binary.
    pub(crate) fn migrate_backup(&self, binding: &Binding) -> anyhow::Result<()> {
        self.migrate_backup_with(binding, &mut || Ok(()))
    }
    pub(crate) fn migrate_backup_with(
        &self,
        binding: &Binding,
        cut: &mut impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let Ok(text) = self.read_text(BACKUP) else {
            return Ok(());
        };
        let Ok(previous) = Stored::parse(&text) else {
            return Ok(());
        };
        if !previous.needs_migration() || previous.check(binding).is_err() {
            return Ok(());
        }
        // A verified primary must not depend on an older backup's semantics.
        // Plan before any write, and retain refused bytes and their diagnostic.
        // Persistence and interruption errors below still propagate.
        let planned = match &previous {
            Stored::Current(record) => {
                crate::registry_migration::plan_after_content(record.clone(), &text).map(|_| ())
            }
            Stored::Format4(record) => crate::migration::plan(*record.clone(), &text).map(|_| ()),
        };
        if let Err(error) = planned {
            crate::registry_migration::preserve_interval(
                self,
                format!(
                    "desktop.previous.refused-{}",
                    settings::source_digest(&text)
                ),
                FORMAT,
                &text,
                &serde_json::json!({"status":"refused", "backup":BACKUP,
                    "error":error.to_string()}),
            )?;
            return Ok(());
        }
        self.prepare_backup_with(previous, &text, cut)?;
        Ok(())
    }
    // Work from the verified bytes already read, including during recovery.
    fn prepare_backup(&self, previous: Stored, text: &str) -> anyhow::Result<Accepted> {
        self.prepare_backup_with(previous, text, &mut || Ok(()))
    }
    fn prepare_backup_with(
        &self,
        previous: Stored,
        text: &str,
        cut: &mut impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Accepted> {
        if !previous.needs_migration() {
            let Stored::Current(record) = previous else {
                unreachable!()
            };
            return Ok(crate::registry_migration::plan_after_content(record, text)?.0);
        }
        let previous = match previous {
            Stored::Current(record) => {
                let (accepted, report) =
                    crate::registry_migration::plan_after_content(record.clone(), text)?;
                crate::registry_migration::preserve_with(
                    self, &record, text, &report, BACKUP, cut,
                )?;
                accepted
            }
            Stored::Format4(record) => {
                let planned = crate::migration::plan(*record, text)?;
                crate::registry_migration::preserve_interval(
                    self,
                    format!("desktop.previous.format{}", planned.record.from_format),
                    FORMAT,
                    text,
                    &serde_json::to_value(&planned.record)?,
                )?;
                planned.accepted
            }
        };
        cut()?;
        self.replace(BACKUP, &encode(&previous)?)?;
        cut()?;
        Ok(previous)
    }
    fn path(&self) -> PathBuf {
        self.root.join(PRIMARY)
    }
    fn backup(&self) -> PathBuf {
        self.root.join(BACKUP)
    }
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
    fn prelock_fence(root: &Path) -> anyhow::Result<()> {
        let directory = open_directory(root)?;
        Self::prelock_bytes(open_in(&directory, PRIMARY, libc::O_RDONLY).and_then(read_bytes))
    }
    fn prelock_bytes(read: anyhow::Result<Vec<u8>>) -> anyhow::Result<()> {
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(e) => {
                if e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                    matches!(io.raw_os_error(), Some(libc::ENOENT) | Some(libc::EACCES))
                }) {
                    // Open reports the lost/unreadable primary after taking the
                    // lock. Its intervening check_root only reads metadata and
                    // opens the existing lock: it writes nothing.
                    return Ok(()); // Unavailable headers are handled by open.
                }
                // EPERM can mean an access-policy/security failure rather than
                // ordinary file permissions. Preserve that raw error for diagnosis.
                return Err(e);
            }
        };
        if let Ok(text) = std::str::from_utf8(&bytes) {
            header_fence(text)?;
        }
        Ok(())
    }
    pub(crate) fn exists(&self, name: &str) -> anyhow::Result<bool> {
        match open_in(&self.directory, name, libc::O_RDONLY) {
            Ok(_) => Ok(true),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
    pub(crate) fn read(&self, name: &str) -> anyhow::Result<Vec<u8>> {
        read_bytes(open_in(&self.directory, name, libc::O_RDONLY)?)
    }
    pub(crate) fn read_text(&self, name: &str) -> anyhow::Result<String> {
        Ok(String::from_utf8(self.read(name)?)?)
    }
    /// Replace `name` with `bytes` through the synced atomic path.
    pub(crate) fn replace(&self, name: &str, bytes: &[u8]) -> anyhow::Result<()> {
        self.check_root()?;
        config::atomic::replace_in(&self.directory, name.as_ref(), bytes)?;
        self.check_root()
    }
    /// A hard link of `from` as `to`, synced: the inode stays present
    /// across every crash cut.
    pub(crate) fn link(&self, from: &str, to: &str) -> anyhow::Result<()> {
        let (from, to) = (std::ffi::CString::new(from)?, std::ffi::CString::new(to)?);
        if unsafe {
            libc::linkat(
                self.directory.as_raw_fd(),
                from.as_ptr(),
                self.directory.as_raw_fd(),
                to.as_ptr(),
                0,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        self.directory.sync_all()?;
        Ok(())
    }
    /// Write `bytes` as the kept record `name`, which is never rewritten: a
    /// run that finds the same bytes there does nothing, and one that finds
    /// other bytes (an earlier migration or downgrade) first keeps those as
    /// `<stem>.superseded-<uuid><extension>`.
    pub(crate) fn keep(&self, name: &str, bytes: &[u8]) -> anyhow::Result<()> {
        match self.read(name) {
            Ok(existing) if existing == bytes => return Ok(()),
            Ok(_) => {
                let (stem, extension) = name
                    .split_once('.')
                    .map_or((name, String::new()), |(s, e)| (s, format!(".{e}")));
                let superseded = format!(
                    "{stem}.superseded-{}{extension}",
                    uuid::Uuid::now_v7().simple()
                );
                self.link(name, &superseded)?;
            }
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
            Err(e) => return Err(e),
        }
        self.replace(name, bytes)
    }
    fn check_root(&self) -> anyhow::Result<()> {
        let path = std::fs::symlink_metadata(&self.root)?;
        let held = self.directory.metadata()?;
        anyhow::ensure!(
            path.is_dir() && path.dev() == held.dev() && path.ino() == held.ino(),
            "profile directory replaced or detached; restart required"
        );
        let lock = open_in(&self.directory, LOCK, libc::O_RDONLY)?.metadata()?;
        let held_lock = self.writer_lock.metadata()?;
        anyhow::ensure!(
            lock.dev() == held_lock.dev() && lock.ino() == held_lock.ino(),
            "profile writer lock replaced; restart required"
        );
        Ok(())
    }
    pub fn commit(&mut self, current: &Accepted, next: &Accepted) -> anyhow::Result<()> {
        self.commit_using(current, next, |dir, name, bytes| {
            config::atomic::replace_in(dir, name.as_ref(), bytes)
        })
    }
    fn commit_using(
        &mut self,
        current: &Accepted,
        next: &Accepted,
        mut replace: impl FnMut(&File, &str, &[u8]) -> Result<(), config::atomic::ReplaceError>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.recovering,
            "store outcome unknown; restart/readback recovery required"
        );
        anyhow::ensure!(
            current.format == FORMAT
                && next.format == FORMAT
                && current.registry_version == registry::REGISTRY_VERSION
                && next.registry_version == registry::REGISTRY_VERSION
                && current.interpretation_revision == crate::design_transition::revision()
                && next.interpretation_revision == crate::design_transition::revision(),
            "store writes require migrated format {FORMAT}, current registry and interpretation"
        );
        if let Err(error) = self.check_root() {
            self.recovering = true;
            return Err(error);
        }
        next.check(&current.binding)?;
        next.effective()?;
        // Last-good copy is made durable before replacing the accepted document.
        replace(&self.directory, BACKUP, &encode(current)?)?;
        if let Err(error) = replace(&self.directory, PRIMARY, &encode(next)?) {
            self.recovering = error.may_have_replaced;
            return Err(error.into());
        }
        if let Err(error) = self.check_root() {
            self.recovering = true;
            return Err(error);
        }
        Ok(())
    }
}
pub(crate) fn encode<T: Serialize>(data: &T) -> anyhow::Result<Vec<u8>> {
    let bytes = strict::to_string_pretty(data)?.into_bytes();
    anyhow::ensure!(
        bytes.len() <= MAX_STORE_BYTES as usize,
        "accepted document limit exceeded"
    );
    Ok(bytes)
}
pub(crate) fn open_in(directory: &File, name: &str, flags: libc::c_int) -> anyhow::Result<File> {
    anyhow::ensure!(
        !name.contains('/') && name != "." && name != "..",
        "single file name required"
    );
    let name = std::ffi::CString::new(name)?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
pub(crate) fn read_bytes(file: File) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "accepted document is not a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= MAX_STORE_BYTES as usize,
        "accepted document limit exceeded"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn binding() -> Binding {
        Binding {
            instance: "test".into(),
            profile: "default".into(),
        }
    }
    /// `current` at the next revision with a spacious density, resealed.
    fn spacious(current: &Accepted) -> Accepted {
        let mut next = current.clone();
        next.revision = Revision(2);
        next.values
            .insert("appearance.density".into(), json!("spacious"));
        next.effective_map = next.resolve().unwrap().0;
        next.effective_digest = settings::digest(&next.effective_map).unwrap();
        next.seal().unwrap();
        next
    }
    #[test]
    fn prelock_unavailable_headers_defer_but_policy_errors_refuse() {
        for errno in [libc::ENOENT, libc::EACCES] {
            Store::prelock_bytes(Err(std::io::Error::from_raw_os_error(errno).into())).unwrap();
        }
        let error =
            Store::prelock_bytes(Err(std::io::Error::from_raw_os_error(libc::EPERM).into()))
                .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(libc::EPERM)
        );
    }
    #[test]
    fn incoherent_commit_never_calls_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, current) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        let before = store.read(PRIMARY).unwrap();
        let mut next = spacious(&current);
        // Both seals agree with the stored map, but the authored values compile
        // to a different interpretation. Checking only the seals misses this.
        next.values = current.values.clone();
        next.seal().unwrap();
        next.check(&binding()).unwrap();
        let error = store
            .commit_using(&current, &next, |_, _, _| {
                panic!("incoherent candidate reached the writer")
            })
            .unwrap_err();
        assert!(error.to_string().contains("interpretation changed"));
        assert_eq!(store.read(PRIMARY).unwrap(), before);
        assert!(!store.exists(BACKUP).unwrap());
        assert!(!store.recovering);
    }
    #[test]
    fn ambiguous_primary_sync_fences_mutations_and_reload_resolves_accepted_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, current) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        let mut next = spacious(&current);
        next.receipts.push(Receipt {
            operation_id: "ambiguous".into(),
            request_digest: "a".repeat(64),
            incarnation: next.incarnation.clone(),
            revision: next.revision,
            outcome: Outcome::Changed,
        });
        next.seal().unwrap();
        let result = store.commit_using(&current, &next, |dir, name, bytes| {
            config::atomic::replace_in(dir, name.as_ref(), bytes)?;
            if name == PRIMARY {
                Err(config::atomic::ReplaceError {
                    stage: config::atomic::Stage::DirectorySync,
                    may_have_replaced: true,
                    source: std::io::Error::other("injected ambiguous sync outcome"),
                })
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert!(store.recovering);
        assert!(store.commit(&current, &next).is_err());
        drop(store);
        let (_, accepted) = Store::open(dir.path(), &binding()).unwrap();
        assert_eq!(accepted.revision, Revision(2));
        assert_eq!(accepted.receipts[0].operation_id, "ambiguous");
    }
    #[test]
    fn rebind_reseals_primary_and_backup_under_the_new_instance() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, current) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        let next = spacious(&current);
        store.commit(&current, &next).unwrap();
        // A serving writer holds the lock: rebind is refused at once.
        let renamed = Binding {
            instance: "renamed".into(),
            profile: "default".into(),
        };
        assert!(Store::rebind(dir.path(), &binding(), renamed.clone()).is_err());
        drop(store);

        let (accepted, changed) = Store::rebind(dir.path(), &binding(), renamed.clone()).unwrap();
        assert!(changed);
        assert_eq!(accepted.binding, renamed);
        assert_eq!(accepted.revision, Revision(2));
        assert_eq!(accepted.incarnation, next.incarnation);
        let backup: Accepted =
            strict::from_str(&std::fs::read_to_string(dir.path().join(BACKUP)).unwrap()).unwrap();
        backup.check(&renamed).unwrap();
        assert!(Store::open(dir.path(), &binding()).is_err());
        let (_, opened) = Store::open(dir.path(), &renamed).unwrap();
        assert_eq!(opened.values["appearance.density"], "spacious");

        // Again is a no-op; a wrong `from` is refused.
        let (_, changed) = Store::rebind(dir.path(), &binding(), renamed.clone()).unwrap();
        assert!(!changed);
        let other = Binding {
            instance: "other".into(),
            profile: "default".into(),
        };
        assert!(Store::rebind(dir.path(), &other, binding()).is_err());
    }
    #[test]
    fn rebind_finishes_a_run_interrupted_after_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, current) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        let mut next = current.clone();
        next.revision = Revision(2);
        next.seal().unwrap();
        store.commit(&current, &next).unwrap();
        drop(store);
        // The state a crash between the two writes leaves: backup under the
        // new binding, primary still under the old one.
        let renamed = Binding {
            instance: "renamed".into(),
            profile: "default".into(),
        };
        let mut backup = current.clone();
        backup.binding = renamed.clone();
        backup.seal().unwrap();
        std::fs::write(dir.path().join(BACKUP), encode(&backup).unwrap()).unwrap();
        assert!(Store::open(dir.path(), &renamed).is_err());

        let (accepted, changed) = Store::rebind(dir.path(), &binding(), renamed.clone()).unwrap();
        assert!(changed);
        assert_eq!(accepted.revision, Revision(2));
        let kept: Accepted =
            strict::from_str(&std::fs::read_to_string(dir.path().join(BACKUP)).unwrap()).unwrap();
        kept.check(&renamed).unwrap();
        assert_eq!(kept.revision, Revision(1));
        let (_, opened) = Store::open(dir.path(), &renamed).unwrap();
        assert_eq!(opened.revision, Revision(2));
    }
    #[test]
    fn rebind_without_a_backup_and_with_a_bad_one() {
        let renamed = Binding {
            instance: "renamed".into(),
            profile: "default".into(),
        };
        // A fresh profile has no backup yet: the primary alone moves.
        let dir = tempfile::tempdir().unwrap();
        drop(Store::create(dir.path(), binding(), Values::new()).unwrap());
        assert!(!dir.path().join(BACKUP).exists());
        let (accepted, changed) = Store::rebind(dir.path(), &binding(), renamed.clone()).unwrap();
        assert!(changed);
        assert_eq!(accepted.binding, renamed);
        assert!(Store::open(dir.path(), &renamed).is_ok());

        // A damaged backup stops the rebind before anything is written, and
        // the error names the file.
        let dir = tempfile::tempdir().unwrap();
        drop(Store::create(dir.path(), binding(), Values::new()).unwrap());
        let before = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        std::fs::write(dir.path().join(BACKUP), "{ broken").unwrap();
        let error = Store::rebind(dir.path(), &binding(), renamed.clone()).unwrap_err();
        assert!(error.to_string().contains(BACKUP), "{error}");
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), before);
    }
    #[test]
    fn rebind_moves_a_backup_left_under_the_old_binding() {
        // Primary already under the new binding, backup still under the old
        // one: the backup is re-sealed rather than reported unchanged.
        let dir = tempfile::tempdir().unwrap();
        let (mut store, current) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        let mut next = current.clone();
        next.revision = Revision(2);
        next.seal().unwrap();
        store.commit(&current, &next).unwrap();
        drop(store);
        let renamed = Binding {
            instance: "renamed".into(),
            profile: "default".into(),
        };
        let mut primary = next.clone();
        primary.binding = renamed.clone();
        primary.seal().unwrap();
        std::fs::write(dir.path().join(PRIMARY), encode(&primary).unwrap()).unwrap();

        let (_, changed) = Store::rebind(dir.path(), &binding(), renamed.clone()).unwrap();
        assert!(changed);
        let backup: Accepted =
            strict::from_str(&std::fs::read_to_string(dir.path().join(BACKUP)).unwrap()).unwrap();
        backup.check(&renamed).unwrap();
        let (_, changed) = Store::rebind(dir.path(), &binding(), renamed).unwrap();
        assert!(!changed);
    }
    #[test]
    fn writer_lock_and_missing_store_do_not_materialise_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Store::open(dir.path(), &binding()).is_err());
        assert!(!dir.path().join(PRIMARY).exists());
        let (first, _) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        assert!(Store::open(dir.path(), &binding()).is_err());
        drop(first);
        assert!(Store::open(dir.path(), &binding()).is_ok());
    }
    /// Strict data has one number type: whole numbers come back as floats,
    /// and the canonical form puts them back, so the seal survives.
    #[test]
    fn numbers_survive_the_strict_round_trip() {
        let values = canonical(Values::from([
            ("shell.panels.bottom.thickness".into(), json!(56.0)),
            ("accessibility.text_scale".into(), json!(2)),
            ("terminal.padding".into(), json!(4.0)),
            ("terminal.font.size".into(), json!(13.5)),
        ]));
        assert_eq!(values["shell.panels.bottom.thickness"], json!(56));
        assert_eq!(values["accessibility.text_scale"], json!(2.0));
        assert_eq!(values["terminal.padding"], json!(4));
        registry::validate(&values).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (store, created) = Store::create(dir.path(), binding(), values.clone()).unwrap();
        drop(store);
        let (_, opened) = Store::open(dir.path(), &binding()).unwrap();
        assert_eq!(opened.values, values);
        assert_eq!(opened.content_digest, created.content_digest);
    }
    #[test]
    fn existing_integer_radius_is_readable_but_cannot_be_resealed() {
        let dir = tempfile::tempdir().unwrap();
        let (store, mut old) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        old.values.insert("tune.style.field_radius".into(), json!(7));
        old.effective_map = old.resolve().unwrap().0;
        old.effective_digest = settings::digest(&old.effective_map).unwrap();
        // Reproduce the earlier writer's seal over integer values in both maps.
        old.content_digest = old.digest().unwrap();
        std::fs::write(store.path(), encode(&old).unwrap()).unwrap();
        drop(store);
        let (store, mut opened) = Store::open(dir.path(), &binding()).unwrap();
        assert!(!store.restored);
        assert_eq!(opened.values, old.values);
        assert_eq!(opened.content_digest, old.content_digest);
        assert!(opened.seal().is_err());
    }
    #[test]
    fn retire_sets_every_profile_document_aside_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, current) = Store::create(dir.path(), binding(), Values::new()).unwrap();
        store.commit(&current, &spacious(&current)).unwrap();
        // A serving writer holds the lock.
        assert!(Store::retire(dir.path(), &binding()).is_err());
        drop(store);
        let other = Binding {
            instance: "other".into(),
            profile: "default".into(),
        };
        assert!(Store::retire(dir.path(), &other).is_err(), "wrong binding");
        // Interrupted after the backup: the primary is still in place.
        std::fs::rename(
            dir.path().join(BACKUP),
            dir.path().join(format!("{BACKUP}.retired-test")),
        )
        .unwrap();
        let retired = Store::retire(dir.path(), &binding()).unwrap();
        assert_eq!(retired, vec![format!("{PRIMARY}.retired-test")]);
        assert!(!dir.path().join(PRIMARY).exists());
        assert!(dir.path().join(LOCK).exists(), "the lock stays");
        assert!(Store::open(dir.path(), &binding()).is_err());
        assert!(Store::seed(dir.path(), binding(), true).is_err());
        // Again: nothing left to retire, and that is not an error.
        assert!(Store::retire(dir.path(), &binding()).unwrap().is_empty());
        // Retire is final: no fresh profile starts beside the history.
        let error = Store::create(dir.path(), binding(), Values::new())
            .err()
            .unwrap();
        assert!(error.to_string().contains("retire is final"), "{error}");
        assert!(!dir.path().join(PRIMARY).exists());
    }
}
