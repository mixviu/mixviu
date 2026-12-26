// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Wire and stored records for a one-time settings import.
use crate::{Binding, registry::Values};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const PREFIX: &str = "state.imported.";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportRefusal {
    pub code: String,
    pub hint: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportRequest {
    pub binding: Binding,
    pub group: String,
    pub source: String,
    /// Values already mapped to canonical destination paths by the importer.
    #[serde(default)]
    pub changes: Values,
    /// Explicit permission to seed these otherwise ambiguous keys.
    #[serde(default)]
    pub seed_ambiguous: BTreeSet<String>,
    /// Unscoped sources belong to the default profile unless copied explicitly.
    #[serde(default)]
    pub copy_to_profile: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Marker {
    Pending {
        claims: BTreeSet<String>,
    },
    Completed {
        source: String,
        imported: Vec<String>,
        kept: Vec<String>,
        refused: BTreeMap<String, ImportRefusal>,
        skipped: bool,
    },
}
