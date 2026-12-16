// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Render targets, FBO attachments, depth/stencil, blending, blit, and readPixels.

mod blit;
mod clear;
mod geometry;
mod lifecycle;
mod plane;
mod readback;
mod state;

#[cfg(test)]
mod tests;

pub(crate) use geometry::dst_topdown_region;
pub use lifecycle::{RenderTarget, MAX_TARGET_DIM};
pub use plane::{ColorFormat, ColorPlane, Rgba8Bytes, TileClean, TILE_CLEAN_SIZE};
pub use readback::{
    INVALID_ENUM, INVALID_OPERATION, INVALID_VALUE, MAX_READ_PIXELS_BYTES, OUT_OF_MEMORY,
};
pub use state::{
    blend_rgba, stencil_test, stencil_write, BlendEquation, BlendFactor, BlendState, CompareFunc,
    DepthState, Rect, StencilFace, StencilOp, StencilState,
};
