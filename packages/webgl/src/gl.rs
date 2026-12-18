// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebGL 1 & WebGL 2 state machine, object registries, and memory budget enforcement.

pub mod constants;

mod attrib;
mod buffers;
mod commands;
mod compressed_textures;
mod draw;
mod format_validation;
mod framebuffers;
mod msaa;
mod prelude;
mod program_slab;
mod programs;
mod source_pack;
mod state;
mod tex_rgba8;
mod textures;
mod transform_feedback;
mod types;
mod vertex;

#[cfg(test)]
mod tests;

pub use state::GlContext;
pub use types::{
    ContextConfig, GlQuality, ParameterValue, DEFAULT_MAX_MEMORY_BYTES, MAX_LIVE_OBJECTS,
    MAX_SHADER_SOURCE_BYTES, MAX_UBO_BINDINGS, MAX_VERTEX_ATTRIBS,
};
