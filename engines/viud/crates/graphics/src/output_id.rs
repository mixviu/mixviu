// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A stable numeric id for an output, as the frame trace records it.

/// Identifies a compositor output by a STABLE id derived from its identity
/// (the live connector/protocol name) — not a positional index, so it survives
/// hotplug reordering and means the same monitor in every trace span. ALWAYS
/// build it with [`OutputId::from_key`] from the same `output_key` the rim uses
/// (every backend, incl. single-output / winit); never key an output by its
/// positional index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputId(pub u64);

impl OutputId {
    /// Stable id for an output's runtime connector/protocol key. FNV-1a 64-bit —
    /// deterministic and dependency-free, so every caller derives the SAME id for
    /// the same monitor without sharing any state or a positional index.
    pub fn from_key(key: &str) -> Self {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in key.as_bytes() {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        OutputId(hash)
    }
}
