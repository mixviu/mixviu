// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Recording encoding: the lossless VFL video writer behind `comp.record.*`.
//! It runs on its own thread, isolated from the render path.

pub mod vfl;

pub use vfl::VideoEncoder;
