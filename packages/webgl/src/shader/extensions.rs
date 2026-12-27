// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shader extension support and per-line active extension state.

/// Extensions a context supports for GLSL ES 1.00 shader feature gating.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShaderExtensions {
    pub oes_standard_derivatives: bool,
    pub ext_frag_depth: bool,
    pub ext_shader_texture_lod: bool,
    pub ext_draw_buffers: bool,
}

impl ShaderExtensions {
    /// Every gated shader extension enabled, for standalone tests without a context.
    pub fn all() -> Self {
        Self {
            oes_standard_derivatives: true,
            ext_frag_depth: true,
            ext_shader_texture_lod: true,
            ext_draw_buffers: true,
        }
    }

    /// Whether the named extension is supported, or `None` for an unknown name.
    pub fn supported(self, name: &str) -> Option<bool> {
        match name {
            "GL_OES_standard_derivatives" => Some(self.oes_standard_derivatives),
            "GL_EXT_frag_depth" => Some(self.ext_frag_depth),
            "GL_EXT_shader_texture_lod" => Some(self.ext_shader_texture_lod),
            "GL_EXT_draw_buffers" => Some(self.ext_draw_buffers),
            _ => None,
        }
    }

    /// Sets one known extension's active bit.
    pub fn set(&mut self, name: &str, enabled: bool) {
        match name {
            "GL_OES_standard_derivatives" => self.oes_standard_derivatives = enabled,
            "GL_EXT_frag_depth" => self.ext_frag_depth = enabled,
            "GL_EXT_shader_texture_lod" => self.ext_shader_texture_lod = enabled,
            "GL_EXT_draw_buffers" => self.ext_draw_buffers = enabled,
            _ => {}
        }
    }

    /// Disables every extension, as `#extension all : disable` does.
    pub fn disable_all(&mut self) {
        *self = Self::default();
    }
}

/// Extension states in source order, each starting at a preprocessor line.
#[derive(Clone, Debug, Default)]
pub struct ExtensionTimeline {
    events: Vec<(u32, ShaderExtensions)>,
}

impl ExtensionTimeline {
    /// Records the active state after the directive on `line`.
    pub fn record(&mut self, line: u32, active: ShaderExtensions) {
        self.events.push((line, active));
    }

    /// Active extensions for a token on `line`; directives apply to later code.
    pub fn active_at(&self, line: u32) -> ShaderExtensions {
        let mut active = ShaderExtensions::default();
        for &(event_line, state) in &self.events {
            if event_line > line {
                break;
            }
            active = state;
        }
        active
    }

    /// Active extensions after the last directive in the source.
    pub fn final_state(&self) -> ShaderExtensions {
        self.events
            .last()
            .map_or_else(ShaderExtensions::default, |&(_, state)| state)
    }
}
