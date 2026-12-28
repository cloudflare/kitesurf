// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-dependency SIMD128 software WebGL 1 & WebGL 2 renderer.

// The renderer is pure safe Rust: every SIMD path goes through the `core::arch` intrinsics'
// safe wrappers, so no code may reintroduce `unsafe` here.
#![forbid(unsafe_code)]
// Compile-time and setup functions are marked `#[optimize(size)]`; per-draw and per-pixel code
// stays at the crate's opt-level.
#![feature(optimize_attribute)]

pub mod cmd;
pub mod draw_state;
pub mod gl;
pub(crate) mod gl_enums;
mod keyed_sort;
pub mod math;
pub mod raster;
pub mod shader;
pub mod target;
pub mod texture;
