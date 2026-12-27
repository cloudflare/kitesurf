// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paint scenes (record, decode, replay), canvas rasterization, and PDF and image
//! output.

pub(crate) mod scene_record;
#[allow(
    dead_code,
    reason = "Shared codec; each crate uses a subset of its encode/decode entry points."
)]
pub(crate) mod quad2x2;
pub(crate) mod scene_decode;
pub(crate) mod scene_replay;
pub(crate) mod font_container;
pub(crate) mod png_fast;
pub(crate) mod screenshot;
pub(crate) mod canvas2d;
pub(crate) mod canvas_svg;
pub(crate) mod pdf;
#[cfg(all(
    feature = "pdf",
    any(feature = "scene-rasterizer-wasm", feature = "native-host", test)
))]
pub(crate) mod pdf_paint;
pub(crate) mod damage;
pub(crate) mod render;
pub(crate) mod canvas;
pub(crate) mod print;
pub(crate) mod wave_sink;

#[cfg(test)]
mod tests;
