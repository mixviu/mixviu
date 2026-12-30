// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Error types for the runtime layer.
//!
//! Every fallible operation in this crate funnels through one of these.

use thiserror;

#[derive(Debug, thiserror::Error)]
pub enum WgpuContextError {
    /// viud: wgpu's GL backend could not wrap the compositor's EGL context.
    #[error("wgpu GL backend could not create an adapter over the compositor's EGL context")]
    NoAdapter,

    #[error("failed to create the wgpu GL device: {0}")]
    DeviceCreation(wgpu::RequestDeviceError),
}

#[derive(Debug, thiserror::Error)]
pub enum WgpuImportError {
    /// viud: the context is GL-only now; anything else is a wiring mistake.
    #[error("wgpu device isn't on the GL backend")]
    NotGlBackend,

    #[error("GL texture name is 0")]
    NullTexture,
}

/// Aggregate error for `UiSurface` operations (GL texture + its wgpu wrap).
#[derive(Debug, thiserror::Error)]
pub enum SurfaceError {
    /// viud: the GL texture UI renders into could not be allocated.
    #[error("gles texture allocation: {0}")]
    GlesTexture(smithay::backend::renderer::gles::GlesError),

    #[error("wgpu import: {0}")]
    WgpuImport(#[from] WgpuImportError),
}
