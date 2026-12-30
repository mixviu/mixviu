// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Frame planning: Status -> ordered list of passes.
//!
//! This crate owns the knowledge that used to be duplicated as a
//! `(render_scene, render_lock)` match in both backends. Backends execute the
//! plan; they do not derive it.

use world::state::Status;

/// A render pass kind. The *meaning* of each kind (which element source feeds
/// it) is compositor vocabulary; backends only map kinds to element sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePass {
    /// The desktop scene (windows, layers).
    Scene,
    // The session-lock and picker-overlay passes are not part of this plan.
}

#[derive(Debug, Clone, Default)]
pub struct FramePlan {
    pub passes: Vec<FramePass>,
}

impl FramePlan {
    pub fn is_empty(&self) -> bool {
        self.passes.is_empty()
    }

    pub fn has_pass(&self, pass: FramePass) -> bool {
        self.passes.contains(&pass)
    }
}

/// Encode the pass ordering:
/// - Running   -> Scene
/// - Terminate -> (empty)
pub fn plan(status: &Status) -> FramePlan {
    let passes = match status {
        Status::Running => vec![FramePass::Scene],
        Status::Terminate => vec![],
    };
    FramePlan { passes }
}
