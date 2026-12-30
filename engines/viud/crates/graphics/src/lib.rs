// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! graphics: GPU plumbing beneath the renderers. `surface` runs wgpu on its GL
//! backend over the compositor's own EGL context so UI draws into textures
//! the GLES renderer composites; `capture` is the recording writer (lossless
//! VFL); `bridge` carries the publish/wake/retire handshakes between
//! off-thread producers and the compositor loop.

#[macro_use]
extern crate model;

pub mod bridge;
pub mod capture;
pub mod output_id;
pub mod surface;
