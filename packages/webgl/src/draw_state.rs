// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared draw-state and clip-space vertex types connecting `gl` and `raster`.

use crate::shader::ir::{MAX_MRT_OUTPUTS, MAX_VARYING_SLOTS};
use crate::target::{BlendState, DepthState, Rect, StencilState};

/// WebGL draw primitive topology.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimitiveMode {
    Points,
    Lines,
    LineLoop,
    LineStrip,
    Triangles,
    TriangleStrip,
    TriangleFan,
}

impl PrimitiveMode {
    pub const fn from_gl(mode: u32) -> Option<Self> {
        match mode {
            0x0000 => Some(Self::Points),
            0x0001 => Some(Self::Lines),
            0x0002 => Some(Self::LineLoop),
            0x0003 => Some(Self::LineStrip),
            0x0004 => Some(Self::Triangles),
            0x0005 => Some(Self::TriangleStrip),
            0x0006 => Some(Self::TriangleFan),
            _ => None,
        }
    }
}

/// Face culling selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CullMode {
    None,
    Front,
    Back,
    FrontAndBack,
}

/// Front-facing winding order in WebGL window coordinates (Y-up).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontFace {
    Ccw,
    Cw,
}

/// Post-vertex-shader clip-space vertex with `gl_Position`, `gl_PointSize`, and varyings.
#[derive(Clone, Copy, Debug)]
pub struct ClipVertex {
    pub clip: [f32; 4],
    pub point_size: f32,
    pub varyings: [f32; MAX_VARYING_SLOTS],
}

impl Default for ClipVertex {
    fn default() -> Self {
        Self {
            clip: [0.0, 0.0, 0.0, 1.0],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        }
    }
}

/// Floats one compact vertex stores before its varyings: clip xyzw plus point size.
pub const CLIP_HEADER_FLOATS: usize = 5;

/// Most floats one compact vertex can hold: the clip header plus every varying slot.
pub const MAX_VERTEX_FLOATS: usize = CLIP_HEADER_FLOATS + MAX_VARYING_SLOTS;

/// Vertices one clipped polygon can reach after clipping against three half-spaces.
pub const MAX_CLIP_VERTS: usize = 8;

/// Fixed scratch for one clipped polygon, `MAX_VERTEX_FLOATS` per vertex, indexed by stride.
pub type ClipPoly = [[f32; MAX_VERTEX_FLOATS]; MAX_CLIP_VERTS];

/// Compact clip vertices: `[clip_x, clip_y, clip_z, clip_w, point_size, v0..]` per vertex.
/// A draw keeps only `5 + vary_stride` floats per vertex, not the fixed `ClipVertex` size.
#[derive(Clone, Debug, Default)]
pub struct ClipVerts {
    stride: usize,
    data: Vec<f32>,
}

impl ClipVerts {
    pub fn new() -> Self {
        Self {
            stride: 0,
            data: Vec::new(),
        }
    }

    /// Starts a draw that stores `vary_stride` varying floats per vertex.
    pub fn begin(&mut self, vary_stride: usize) {
        self.stride = CLIP_HEADER_FLOATS + vary_stride.min(MAX_VARYING_SLOTS);
        self.data.clear();
    }

    /// Floats per vertex, `5 + vary_stride` while a draw is open.
    pub fn stride(&self) -> usize {
        self.stride
    }

    pub fn len(&self) -> usize {
        self.data.len().checked_div(self.stride).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn flat(&self) -> &[f32] {
        &self.data
    }

    pub fn flat_mut(&mut self) -> &mut Vec<f32> {
        &mut self.data
    }

    pub fn clear(&mut self) {
        self.data.clear();
    }

    /// Retained heap bytes, so a one-off draw cannot pin an oversized buffer.
    pub fn capacity_bytes(&self) -> usize {
        self.data
            .capacity()
            .saturating_mul(core::mem::size_of::<f32>())
    }
}

/// Fixed-function rasterization and per-fragment pipeline state snapshot for one draw call.
#[derive(Clone, Copy, Debug)]
pub struct DrawState {
    /// Viewport in WebGL bottom-left coordinates `(x, y, width, height)`.
    pub viewport: Rect,
    /// Optional scissor rect in WebGL bottom-left coordinates (`Some` when `SCISSOR_TEST` on).
    pub scissor: Option<Rect>,
    pub cull_mode: CullMode,
    pub front_face: FrontFace,
    pub depth: DepthState,
    pub stencil: StencilState,
    pub blend: BlendState,
    pub color_mask: [bool; 4],
    pub polygon_offset_enabled: bool,
    pub polygon_offset_factor: f32,
    pub polygon_offset_units: f32,
    pub line_width: f32,
    /// Maps shader color output index `i` to `RenderTarget.colors[att]` (`None` disables output).
    pub draw_buffers: [Option<usize>; MAX_MRT_OUTPUTS],
    /// `alpha: false` drawing buffer: every written pixel stores an opaque alpha, with no
    /// post-draw pass over the plane and no read-modify-write of untouched pixels.
    pub force_opaque_alpha: bool,
    /// Subpixel sample offset `(dx, dy)` in screen pixels (top-down).
    pub sample_offset: [f32; 2],
    /// When `Some(t)`, fragments whose color-output-0 alpha is not `>= t` are discarded.
    pub alpha_to_coverage_threshold: Option<f32>,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            viewport: Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            },
            scissor: None,
            cull_mode: CullMode::None,
            front_face: FrontFace::Ccw,
            depth: DepthState::default(),
            stencil: StencilState::default(),
            blend: BlendState::default(),
            color_mask: [true; 4],
            polygon_offset_enabled: false,
            polygon_offset_factor: 0.0,
            polygon_offset_units: 0.0,
            line_width: 1.0,
            draw_buffers: [Some(0), None, None, None],
            force_opaque_alpha: false,
            sample_offset: [0.0, 0.0],
            alpha_to_coverage_threshold: None,
        }
    }
}
