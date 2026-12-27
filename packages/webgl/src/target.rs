// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Render targets, FBO attachments, depth/stencil, blending, blit, and readPixels.

// Submodules live under `render_target/` because `REPO.bazel` and `.gitignore` ignore `**/target`.
#[path = "render_target/blit.rs"]
mod blit;
#[path = "render_target/clear.rs"]
mod clear;
#[path = "render_target/geometry.rs"]
mod geometry;
#[path = "render_target/lifecycle.rs"]
mod lifecycle;
#[path = "render_target/plane.rs"]
mod plane;
#[path = "render_target/readback.rs"]
mod readback;
#[path = "render_target/state.rs"]
mod state;

#[cfg(test)]
#[path = "render_target/tests/mod.rs"]
mod tests;

pub(crate) use geometry::dst_topdown_region;
pub(crate) use lifecycle::depth_plane_mut;
pub use lifecycle::{RenderTarget, MAX_TARGET_DIM};
pub use plane::{ColorFormat, ColorPlane, Rgba8Bytes, TileClean, TILE_CLEAN_SIZE};
pub use readback::{
    INVALID_ENUM, INVALID_OPERATION, INVALID_VALUE, MAX_READ_PIXELS_BYTES, OUT_OF_MEMORY,
};
pub use state::{
    blend_rgba, stencil_test, stencil_write, BlendEquation, BlendFactor, BlendState, CompareFunc,
    DepthState, Rect, StencilFace, StencilOp, StencilState,
};
