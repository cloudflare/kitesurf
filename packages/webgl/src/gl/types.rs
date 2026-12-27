// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared constants, resource records, byte accounting, and clip-cache types.

use super::prelude::*;
use crate::texture::PACK_MIN_TEXELS;
use std::rc::Rc;

pub(super) struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u32(u32::from(byte));
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = u64::from(value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct IdBuildHasher;

impl BuildHasher for IdBuildHasher {
    type Hasher = IdHasher;

    fn build_hasher(&self) -> IdHasher {
        IdHasher(0)
    }
}

/// Object-id registry, avoiding SipHash on sequential internal ids in hot draw lookups.
/// Ids `1..=MAX_FLAT_ID` hit a flat slab; id 0 and synthetic ids use a sparse map.
#[derive(Clone, Debug)]
pub(super) struct IdMap<V> {
    slots: Vec<Option<(u32, V)>>,
    len: usize,
    #[allow(clippy::box_collection)]
    overflow: Option<Box<HashMap<u32, V, IdBuildHasher>>>,
}

const MAX_FLAT_ID: u32 = 131_072;

const fn flat_index(id: u32) -> Option<usize> {
    if id == 0 || id > MAX_FLAT_ID {
        return None;
    }
    Some((id - 1) as usize)
}

impl<V> Default for IdMap<V> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            len: 0,
            overflow: None,
        }
    }
}

impl<V> IdMap<V> {
    #[inline(always)]
    pub(super) fn get(&self, id: &u32) -> Option<&V> {
        match flat_index(*id) {
            Some(index) => self.slots.get(index)?.as_ref().map(|(_, value)| value),
            None => self.overflow.as_ref()?.get(id),
        }
    }

    #[inline(always)]
    pub(super) fn get_mut(&mut self, id: &u32) -> Option<&mut V> {
        match flat_index(*id) {
            Some(index) => self.slots.get_mut(index)?.as_mut().map(|(_, value)| value),
            None => self.overflow.as_mut()?.get_mut(id),
        }
    }

    #[inline(always)]
    pub(super) fn contains_key(&self, id: &u32) -> bool {
        self.get(id).is_some()
    }

    pub(super) fn insert(&mut self, id: u32, value: V) -> Option<V> {
        let Some(index) = flat_index(id) else {
            let map = self.overflow.get_or_insert(Box::new(HashMap::default()));
            let previous = map.insert(id, value);
            self.len += usize::from(previous.is_none());
            return previous;
        };
        if index >= self.slots.len() {
            self.slots.resize_with(index + 1, || None);
        }
        let previous = self.slots[index].replace((id, value));
        self.len += usize::from(previous.is_none());
        previous.map(|(_, value)| value)
    }

    pub(super) fn remove(&mut self, id: &u32) -> Option<V> {
        let Some(index) = flat_index(*id) else {
            let removed = self.overflow.as_mut()?.remove(id);
            self.len -= usize::from(removed.is_some());
            return removed;
        };
        let (_, value) = self.slots.get_mut(index)?.take()?;
        self.len -= 1;
        Some(value)
    }

    #[inline(always)]
    pub(super) fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[allow(dead_code)]
    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.len = 0;
        self.overflow = None;
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&u32, &V)> {
        let flat = self.slots.iter().flatten().map(|(id, v)| (id, v));
        flat.chain(self.overflow.iter().flat_map(|map| map.iter()))
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = (&u32, &mut V)> {
        let flat = self.slots.iter_mut().filter_map(|slot| {
            let (id, value) = slot.as_mut()?;
            Some((&*id, value))
        });
        flat.chain(self.overflow.iter_mut().flat_map(|map| map.iter_mut()))
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = &u32> {
        self.iter().map(|(id, _)| id)
    }

    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.iter_mut().map(|(_, value)| value)
    }
}

pub(super) struct IdMapIter<'a, V> {
    flat: core::slice::Iter<'a, Option<(u32, V)>>,
    overflow: Option<std::collections::hash_map::Iter<'a, u32, V>>,
}

impl<'a, V> Iterator for IdMapIter<'a, V> {
    type Item = (&'a u32, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        if let Some((id, value)) = self.flat.by_ref().flatten().next() {
            return Some((id, value));
        }
        self.overflow.as_mut().and_then(Iterator::next)
    }
}

impl<V> core::ops::Index<&u32> for IdMap<V> {
    type Output = V;

    fn index(&self, id: &u32) -> &Self::Output {
        self.get(id).expect("no entry found for id")
    }
}

impl<'a, V> IntoIterator for &'a IdMap<V> {
    type Item = (&'a u32, &'a V);
    type IntoIter = IdMapIter<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        IdMapIter {
            flat: self.slots.iter(),
            overflow: self.overflow.as_deref().map(HashMap::iter),
        }
    }
}

/// Hard cap on retained GPU-side memory for one context (Workers isolate safety).
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 32 * 1024 * 1024;

/// Maximum shader source length in bytes; longer sources are rejected.
pub const MAX_SHADER_SOURCE_BYTES: usize = 1024 * 1024;

/// Maximum retained shader/program info log; longer messages are truncated on a char boundary.
pub(super) const MAX_INFO_LOG_BYTES: usize = 8 * 1024;

/// Shader info log kept when a compile is refused for memory, if it fits the budget.
pub(super) const SHADER_OOM_LOG: &str = "shader exceeds max_memory_bytes";

/// Program info log kept when a link is refused for memory, if it fits the budget.
pub(super) const PROGRAM_OOM_LOG: &str = "program exceeds max_memory_bytes";

/// Maximum live GL objects (buffers, textures, shaders, programs, framebuffers, etc.).
pub const MAX_LIVE_OBJECTS: usize = 65_536;

/// Maximum mip levels for one texture (`floor(log2(4096)) + 1`).
pub(super) const MAX_TEXTURE_MIP_LEVELS: usize = 32;

/// Bytes charged for one texture's zero-level mask side entry.
pub(super) const TEXTURE_ZERO_ENTRY_BYTES: usize = size_of::<(u32, u64)>();

/// High bit of a texture's zero-level mask marking `texStorage` immutable storage.
pub(super) const TEXTURE_IMMUTABLE_BIT: u64 = 1 << 32;

/// Maximum vertex attribute locations (`MAX_VERTEX_ATTRIBS`).
pub const MAX_VERTEX_ATTRIBS: usize = 16;

/// Maximum identifier length `bindAttribLocation` accepts in WebGL 1.
pub(super) const MAX_PROGRAM_IDENTIFIER_BYTES: usize = 256;

/// Maximum identifier length `bindAttribLocation` accepts in WebGL 2.
pub(super) const MAX_PROGRAM_IDENTIFIER_BYTES_GL2: usize = 1024;

/// Transient budget per vertex buffer in one instanced raster pass: 5 MiB of clip vertices.
pub(super) const MAX_INSTANCED_BATCH_BYTES: usize = 5 * 1024 * 1024;

/// Compact clip bytes one streamed chunk may hold: the 4.5 MiB the fixed 16,384 x 276 B
/// `ClipVertex` transient used, rounded down, so chunking never raises peak memory.
pub(super) const MAX_DRAW_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Retained scratch above this many bytes is released instead of pinned between draws.
pub(super) const MAX_RETAINED_SCRATCH_BYTES: usize = 8 * 1024 * 1024;

/// Unbound FBO targets above this total byte count are evicted to their attachments.
/// 32 MiB keeps post-processing chains (scene plus bloom mip targets) from thrashing.
pub(super) const MAX_INACTIVE_FBO_TARGET_BYTES: usize = 32 * 1024 * 1024;

/// Indices of the last dense dedup input whose remap stays cached in the draw scratch.
pub(super) const MAX_DEDUP_CACHE_INDICES: usize = 65_536;

/// Most element-buffer slices one context keeps in its cross-draw dense dedup cache.
pub(super) const DEDUP_CACHE_MAX_ENTRIES: usize = 256;

/// Total bytes the cross-draw dense dedup cache may retain across all entries.
pub(super) const DEDUP_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Slack above an upload size before a buffer's old capacity is released.
pub(super) const BUFFER_SHRINK_SLACK_BYTES: usize = 64 * 1024;

/// Vertex cap for one streamed chunk or instanced batch, whatever its compact stride.
pub(super) const MAX_DRAW_CHUNK_VERTS: usize = 131_072;

/// Total vertices one draw call may stream, so a single call cannot run unbounded.
pub(super) const MAX_TOTAL_DRAW_VERTS: usize = 4_000_000;

/// Maximum combined texture image units (`MAX_COMBINED_TEXTURE_IMAGE_UNITS`).
pub const MAX_TEXTURE_UNITS: usize = 32;

/// Maximum uniform buffer binding points (`MAX_UNIFORM_BUFFER_BINDINGS`).
pub const MAX_UBO_BINDINGS: usize = 24;

/// `MAX_SAMPLES`, the largest sample count `renderbufferStorageMultisample` accepts.
pub(super) const MAX_SAMPLES: u32 = 4;

/// `MAX_ARRAY_TEXTURE_LAYERS`, the layer cap a 2D array `texImage3D` accepts.
pub(super) const MAX_ARRAY_TEXTURE_LAYERS: u32 = 256;

/// `MAX_UNIFORM_BLOCK_SIZE` reported to shaders and `getParameter`.
pub(super) const MAX_UNIFORM_BLOCK_SIZE: i32 = 16_384;

/// `UNIFORM_BUFFER_OFFSET_ALIGNMENT` reported by `getParameter`.
pub(super) const UNIFORM_BUFFER_OFFSET_ALIGNMENT: i32 = 256;

/// `MAX_TEXTURE_LOD_BIAS` reported by `getParameter`.
pub(super) const MAX_TEXTURE_LOD_BIAS: f32 = 16.0;

/// `MAX_TEXTURE_MAX_ANISOTROPY_EXT` reported by `getParameter`, above the `2.0` floor.
pub(super) const MAX_ANISOTROPY: f32 = 16.0;

/// `MAX_ELEMENTS_VERTICES`/`MAX_ELEMENTS_INDICES` reported by `getParameter`.
pub(super) const MAX_ELEMENTS: i32 = 65_536;

/// `gl_MaxVertexUniformVectors`, matching the ES 3.00 limit the frontend declares.
pub(super) const MAX_VERTEX_UNIFORM_VECTORS: usize = 256;

/// `gl_MaxFragmentUniformVectors`, matching the ES 3.00 limit the frontend declares.
pub(super) const MAX_FRAGMENT_UNIFORM_VECTORS: usize = 224;

/// Extensions implemented for WebGL 1, reported verbatim by `get_supported_extensions`.
pub(super) const WEBGL1_EXTENSIONS: &[&str] = &[
    "OES_standard_derivatives",
    "EXT_shader_texture_lod",
    "OES_vertex_array_object",
    "ANGLE_instanced_arrays",
    "WEBGL_draw_buffers",
    "OES_texture_float",
    "OES_texture_half_float",
    "OES_texture_float_linear",
    "EXT_color_buffer_half_float",
    "WEBGL_depth_texture",
    "OES_element_index_uint",
    "EXT_frag_depth",
    "EXT_sRGB",
    "WEBGL_lose_context",
    "WEBGL_compressed_texture_s3tc",
    "WEBGL_compressed_texture_s3tc_srgb",
    "EXT_texture_compression_rgtc",
];

/// Extensions implemented for WebGL 2; the WebGL 1 list above is core functionality there.
pub(super) const WEBGL2_EXTENSIONS: &[&str] = &[
    "EXT_color_buffer_float",
    "EXT_color_buffer_half_float",
    "OES_texture_float_linear",
    "WEBGL_lose_context",
    "WEBGL_compressed_texture_s3tc",
    "WEBGL_compressed_texture_s3tc_srgb",
    "EXT_texture_compression_rgtc",
];

/// Extensions the page has enabled through `getExtension`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnabledExtensions {
    pub ext_color_buffer_float: bool,
    pub ext_color_buffer_half_float: bool,
    pub oes_texture_float: bool,
    pub oes_texture_float_linear: bool,
    pub oes_texture_half_float: bool,
    pub oes_texture_half_float_linear: bool,
    pub webgl_depth_texture: bool,
    pub ext_srgb: bool,
    pub ext_texture_filter_anisotropic: bool,
    pub oes_standard_derivatives: bool,
    pub ext_frag_depth: bool,
    pub ext_shader_texture_lod: bool,
    pub webgl_draw_buffers: bool,
    pub ext_blend_minmax: bool,
    pub oes_vertex_array_object: bool,
    pub angle_instanced_arrays: bool,
    pub oes_element_index_uint: bool,
    pub ext_float_blend: bool,
    pub khr_parallel_shader_compile: bool,
    pub ext_depth_clamp: bool,
    pub webgl_multi_draw: bool,
    pub ext_render_snorm: bool,
    pub webgl_render_shared_exponent: bool,
    pub webgl_compressed_texture_s3tc: bool,
    pub webgl_compressed_texture_s3tc_srgb: bool,
    pub ext_texture_compression_rgtc: bool,
}

#[cfg(test)]
impl EnabledExtensions {
    /// Every implemented extension enabled, for standalone tests without a context.
    pub fn all() -> Self {
        Self {
            ext_color_buffer_float: true,
            ext_color_buffer_half_float: true,
            oes_texture_float: true,
            oes_texture_float_linear: true,
            oes_texture_half_float: true,
            oes_texture_half_float_linear: true,
            webgl_depth_texture: true,
            ext_srgb: true,
            ext_texture_filter_anisotropic: true,
            oes_standard_derivatives: true,
            ext_frag_depth: true,
            ext_shader_texture_lod: true,
            webgl_draw_buffers: true,
            ext_blend_minmax: true,
            oes_vertex_array_object: true,
            angle_instanced_arrays: true,
            oes_element_index_uint: true,
            ext_float_blend: true,
            khr_parallel_shader_compile: true,
            ext_depth_clamp: true,
            webgl_multi_draw: true,
            ext_render_snorm: true,
            webgl_render_shared_exponent: true,
            webgl_compressed_texture_s3tc: true,
            webgl_compressed_texture_s3tc_srgb: true,
            ext_texture_compression_rgtc: true,
        }
    }
}

/// Canvas and memory configuration for a new context.
#[derive(Clone, Copy, Debug)]
pub struct ContextConfig {
    pub width: u32,
    pub height: u32,
    pub api: GlApi,
    pub depth: bool,
    pub stencil: bool,
    pub alpha: bool,
    pub premultiplied_alpha: bool,
    pub preserve_drawing_buffer: bool,
    pub max_memory_bytes: usize,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: true,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        }
    }
}

/// Opt-in quality knobs that trade a measured amount of fidelity for speed and memory.
/// `exact()` is the default, so every existing bit-exact caller keeps its output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlQuality {
    /// Downgrade `LINEAR_MIPMAP_LINEAR` to `LINEAR_MIPMAP_NEAREST` (4 taps vs 8, ~39 dB).
    /// The sampler copy is lowered per draw, so `getTexParameter` still reports the exact enum.
    pub bilinear_mipmaps: bool,
    /// 2x2 variable-rate shading on safe draws only: no discard, derivatives, `gl_FragCoord`,
    /// `gl_FragDepth`, texture sampling, or non-RGBA8 target. Coverage and depth stay native.
    pub vrs_2x2: bool,
    /// Allow 2x2 VRS on `NEAREST`-filtered samplers for large `>= 512x512` targets, where
    /// shading each quad centre approximates its four covered pixels.
    pub vrs_nearest: bool,
    /// Pack opaque diffuse (non-normal-map) levels with at least `pack_min_texels` texels
    /// as RGB565 (2 B/px).
    pub rgb565_diffuse: bool,
    /// Levels with at least this many texels pack into compact storage (RGB565/narrow);
    /// smaller levels stay expanded `U8` for the L2-resident samplers.
    pub pack_min_texels: usize,
    /// Downscale > 512x512 uploads to 512x512 when texture memory exceeds this many bytes
    /// instead of failing with `OUT_OF_MEMORY` (`0` disables the downscale).
    pub pressure_downscale_bytes: usize,
    /// Cap the default drawing buffer to the CSS display box (`set_display_size`), so a large
    /// canvas paints fewer backing pixels instead of being downscaled after the fact.
    pub clamp_to_display_box: bool,
}

impl GlQuality {
    /// Bit-exact rendering: every knob off, so existing callers and tests are unchanged.
    pub const fn exact() -> Self {
        Self {
            bilinear_mipmaps: false,
            vrs_2x2: false,
            vrs_nearest: false,
            rgb565_diffuse: false,
            pack_min_texels: PACK_MIN_TEXELS,
            pressure_downscale_bytes: 0,
            clamp_to_display_box: false,
        }
    }

    /// Kitesurf's browser defaults: the knobs the lossy study found visually clean.
    pub const fn balanced() -> Self {
        Self {
            bilinear_mipmaps: false,
            vrs_2x2: true,
            vrs_nearest: false,
            rgb565_diffuse: true,
            pack_min_texels: PACK_MIN_TEXELS,
            pressure_downscale_bytes: 48 * 1024 * 1024,
            clamp_to_display_box: true,
        }
    }
}

impl Default for GlQuality {
    fn default() -> Self {
        Self::exact()
    }
}

/// A `getParameter` result, mirroring the WebGL return types per parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum ParameterValue {
    Int(i32),
    Uint(u32),
    Ints(Vec<i32>),
    Uints(Vec<u32>),
    Float(f32),
    Floats(Vec<f32>),
    Bool(bool),
    BoolArray(Vec<bool>),
    String(String),
    /// A parameter this renderer does not expose.
    Unsupported,
}

/// Target class a buffer has been bound to; `ELEMENT_ARRAY_BUFFER` is exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BufferTargetKind {
    Element,
    Other,
}

#[derive(Clone, Debug, Default)]
pub(super) struct BufferObject {
    pub(super) data: Vec<u8>,
    /// Monotonic write generation, so a cache can tell an unchanged VBO from a rewritten one.
    pub(super) version: u64,
    /// Target class this buffer was first bound to, enforcing the WebGL target restrictions.
    pub(super) bound_kind: Option<BufferTargetKind>,
}

/// Shader-input base type class a vertex attribute supplies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum AttribClass {
    #[default]
    Float,
    SignedInt,
    UnsignedInt,
}

/// Identity of a decoded element-buffer range, so a repeated `drawElements` skips decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IndexSource {
    pub(super) buffer: u32,
    pub(super) version: u64,
    pub(super) ty: u32,
    pub(super) offset: usize,
    pub(super) count: usize,
}

/// One slice of a decoded index list, so a repeated draw skips comparing the index bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IndexSlice {
    pub(super) source: IndexSource,
    pub(super) start: usize,
    pub(super) end: usize,
}

/// Cache key of one program's expanded attribute layout on one VAO layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AttributeLayoutKey {
    pub(super) program: u32,
    pub(super) link_gen: u64,
    pub(super) vao: u32,
    pub(super) vao_layout_gen: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct VertexAttrib {
    pub(super) enabled: bool,
    pub(super) size: i32,
    pub(super) ty: u32,
    pub(super) normalized: bool,
    pub(super) stride: i32,
    pub(super) offset: usize,
    pub(super) divisor: u32,
    pub(super) buffer: u32,
    /// Set by `vertexAttribIPointer`, reported by `VERTEX_ATTRIB_ARRAY_INTEGER`.
    pub(super) integer: bool,
    pub(super) generic: [f32; 4],
}

impl VertexAttrib {
    /// Base type class an enabled pointer supplies to the vertex shader.
    pub(super) fn pointer_class(&self) -> AttribClass {
        if !self.integer {
            return AttribClass::Float;
        }
        match self.ty {
            constants::BYTE | constants::SHORT | constants::INT => AttribClass::SignedInt,
            constants::UNSIGNED_BYTE | constants::UNSIGNED_SHORT | constants::UNSIGNED_INT => {
                AttribClass::UnsignedInt
            }
            _ => AttribClass::Float,
        }
    }

    pub(super) const DEFAULT: Self = Self {
        enabled: false,
        size: 4,
        ty: constants::FLOAT,
        normalized: false,
        stride: 0,
        offset: 0,
        divisor: 0,
        buffer: 0,
        integer: false,
        generic: [0.0, 0.0, 0.0, 1.0],
    };
}

impl Default for VertexAttrib {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttribPointer {
    Float,
    Integer,
}

#[derive(Clone, Debug)]
pub(super) struct VertexArray {
    pub(super) attribs: [VertexAttrib; MAX_VERTEX_ATTRIBS],
    pub(super) element_buffer: u32,
    /// Bumped by any attribute layout, enable or generic value change, so a cached draw
    /// key invalidates when the VAO's inputs change.
    pub(super) layout_gen: u64,
}

impl Default for VertexArray {
    fn default() -> Self {
        Self {
            attribs: [VertexAttrib::DEFAULT; MAX_VERTEX_ATTRIBS],
            element_buffer: 0,
            layout_gen: 0,
        }
    }
}

/// Fallback vertex array for a bound id that no longer exists.
pub(super) static EMPTY_VAO: VertexArray = VertexArray {
    attribs: [VertexAttrib::DEFAULT; MAX_VERTEX_ATTRIBS],
    element_buffer: 0,
    layout_gen: 0,
};

/// One active attribute resolved once per draw call, hoisting the buffer lookup and layout.
#[derive(Clone, Copy)]
pub(super) struct ResolvedAttrib {
    pub(super) slot: usize,
    pub(super) enabled: bool,
    pub(super) generic: [f32; 4],
    /// Index into the draw's `[&[u8]; MAX_VERTEX_ATTRIBS]` buffer-slice table.
    pub(super) data_index: u8,
    pub(super) size: usize,
    pub(super) comp_size: usize,
    pub(super) stride: usize,
    pub(super) offset: usize,
    pub(super) ty: u32,
    pub(super) normalized: bool,
    pub(super) divisor: u32,
    pub(super) is_float: bool,
    /// True when the vertex shader declares this input as an integer type, so inexact
    /// 32-bit attribute values keep their raw bit pattern instead of a rounded f32.
    pub(super) integer_input: bool,
}

impl Default for ResolvedAttrib {
    fn default() -> Self {
        Self {
            slot: 0,
            enabled: false,
            generic: [0.0; 4],
            data_index: 0,
            size: 4,
            comp_size: 4,
            stride: 0,
            offset: 0,
            ty: constants::FLOAT,
            normalized: false,
            divisor: 0,
            is_float: true,
            integer_input: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ShaderObject {
    pub(super) stage: u32,
    /// Packed source, so a retained shader keeps a fraction of the GLSL it was given.
    pub(super) source: PackedSource,
    pub(super) compiled: bool,
    pub(super) log: String,
    /// Frontend IR, consumed by the first link so no program keeps a second copy.
    pub(super) raw: Option<Box<RawShader>>,
    /// Set by `delete_shader`; the object is reaped once `attach_count` reaches zero.
    pub(super) deleted: bool,
    /// Programs this shader is attached to, counting one per attaching program.
    pub(super) attach_count: u32,
}

impl ShaderObject {
    /// Rebuilds the frontend IR from the packed source when a later link needs it again.
    pub(super) fn reparse(&self, api: GlApi, supported: ShaderExtensions) -> Option<RawShader> {
        let stage = GlContext::stage_of(self.stage)?;
        glsl::compile_stage_with_extensions(&self.source.unpack(), stage, api, supported).ok()
    }
}

// Workers ship wasm32, where a retained shader must stay inside two 8-byte slots.
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ShaderObject>() <= 48);

/// One resolvable uniform location, including one array element.
#[derive(Clone, Debug)]
pub(super) struct UniformLocationEntry {
    pub(super) vs_offset: Option<u16>,
    pub(super) fs_offset: Option<u16>,
    pub(super) remaining: usize,
    pub(super) is_sampler: bool,
    pub(super) is_bool: bool,
    /// True when the uniform was declared as an array, even at length one.
    pub(super) is_array: bool,
    /// Declared type, so `getUniform` returns the value in the WebGL shape for that type.
    pub(super) ty: GlType,
    /// Sampler slot in the vertex stage, independent of the fragment stage's own slots.
    pub(super) vs_sampler_slot: Option<u8>,
    /// Sampler slot in the fragment stage, independent of the vertex stage's own slots.
    pub(super) fs_sampler_slot: Option<u8>,
}

/// Booleans are lane masks in the VM, so any nonzero scalar becomes all-ones bits.
/// `NaN != 0.0` keeps an already-masked `f32::from_bits(u32::MAX)` value intact.
pub(super) fn bool_lane(value: f32) -> f32 {
    if value != 0.0 {
        f32::from_bits(u32::MAX)
    } else {
        0.0
    }
}

pub(super) fn is_bool_type(ty: GlType) -> bool {
    matches!(
        ty,
        GlType::Bool | GlType::BVec2 | GlType::BVec3 | GlType::BVec4
    )
}

/// True for the integer uniform types, which `getUniform` reports as `Int`/`Ints`.
pub(super) fn is_integer_type(ty: GlType) -> bool {
    matches!(
        ty,
        GlType::Int
            | GlType::IVec2
            | GlType::IVec3
            | GlType::IVec4
            | GlType::UInt
            | GlType::UVec2
            | GlType::UVec3
            | GlType::UVec4
    )
}

/// Texture target a linked sampler uniform binds, so draws read the matching unit slot.
pub(super) fn sampler_texture_target(ty: GlType) -> TextureTarget {
    match ty {
        GlType::SamplerCube
        | GlType::SamplerCubeShadow
        | GlType::ISamplerCube
        | GlType::USamplerCube => TextureTarget::CubeMap,
        GlType::Sampler2DArray
        | GlType::Sampler2DArrayShadow
        | GlType::ISampler2DArray
        | GlType::USampler2DArray => TextureTarget::Tex2DArray,
        GlType::Sampler3D | GlType::ISampler3D | GlType::USampler3D => TextureTarget::Tex3D,
        _ => TextureTarget::Tex2D,
    }
}

/// Texture format family a sampler uniform accepts at draw time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SamplerTypeClass {
    Float,
    SignedInt,
    UnsignedInt,
    Shadow,
}

/// Compatibility class of one linked sampler uniform type.
pub(super) fn sampler_type_class(ty: GlType) -> SamplerTypeClass {
    match ty {
        GlType::Sampler2DShadow | GlType::SamplerCubeShadow | GlType::Sampler2DArrayShadow => {
            SamplerTypeClass::Shadow
        }
        GlType::ISampler2D
        | GlType::ISampler2DArray
        | GlType::ISampler3D
        | GlType::ISamplerCube => SamplerTypeClass::SignedInt,
        GlType::USampler2D
        | GlType::USampler2DArray
        | GlType::USampler3D
        | GlType::USamplerCube => SamplerTypeClass::UnsignedInt,
        _ => SamplerTypeClass::Float,
    }
}

/// True when no draw-level op writes a register that `ShaderVm::init_draw` fills, so its
/// constants, uniforms and setup results survive every draw until the next `init_draw`.
#[inline(never)]
pub(super) fn setup_state_stable(shader: &CompiledShader) -> bool {
    let mut pinned = vec![0u64; shader.num_regs.div_ceil(64)];
    let mut mark = |reg: u16| {
        let bit = reg as usize;
        if let Some(word) = pinned.get_mut(bit >> 6) {
            *word |= 1u64 << (bit & 63);
        }
    };
    for &(reg, _) in &shader.const_inits {
        mark(reg);
    }
    for &(reg, _) in &shader.uniform_inits {
        mark(reg);
    }
    for op in &shader.setup_ops {
        op.for_each_write(&mut mark);
    }
    let mut stable = true;
    let mut check = |reg: u16| {
        let bit = reg as usize;
        if let Some(word) = pinned.get(bit >> 6) {
            stable &= (*word >> (bit & 63)) & 1 == 0;
        }
    };
    for op in &shader.ops {
        op.for_each_write(&mut check);
    }
    stable
}

/// Plane selected for one shared hydration pass during FBO refresh.
pub(super) enum HydratePlane<'a> {
    Color {
        attachment: Attachment,
        plane: &'a mut ColorPlane,
    },
    Depth {
        attachment: Option<Attachment>,
        plane: &'a mut [f32],
    },
    Stencil {
        attachment: Option<Attachment>,
        plane: &'a mut [u8],
    },
}

/// How one uniform-block member's 32-bit lanes decode into the VM uniform slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UboLaneKind {
    Float,
    Int,
    Uint,
    Bool,
}

/// One uniform-block field copy from a bound buffer into a stage uniform buffer.
#[derive(Clone, Copy, Debug)]
pub(super) struct UniformBlockCopy {
    pub(super) is_vs: bool,
    pub(super) dst: usize,
    pub(super) buffer_id: u32,
    pub(super) byte: usize,
    pub(super) count: usize,
    pub(super) lane_kind: UboLaneKind,
}

/// Most draw-time constant-uniform specializations one program keeps; adding another evicts
/// the oldest, so a varying uniform still gets a folded stage.
pub(super) const MAX_FS_SPEC_VARIANTS: usize = 4;

/// One fragment stage specialized for the constant values of `ProgramObject::fs_branch_slots`.
#[derive(Clone, Debug)]
pub(super) struct FsSpecVariant {
    /// `f32::to_bits()` of each branch slot, in `fs_branch_slots` order.
    pub(super) key: Box<[u32]>,
    /// The program with this variant's fragment stage, sharing every other linked table.
    pub(super) program: Box<CompiledProgram>,
    /// Kernel recognized for the specialized stage before compaction, as `link_program` does.
    pub(super) fast_kernel: Option<Box<NativeFragKernel>>,
}

/// One folded vertex-stage plan, keyed by the draw it was folded for.
#[derive(Clone, Debug)]
pub(super) struct VsPlanCache {
    /// `(program, vs_uniform_gen, instance-attribute mask)` the plan was prepared from.
    pub(super) key: (u32, u64, u64),
    pub(super) plan: VsFastPlan,
}

/// Rebuilds the folded vertex plan when the draw key changes, recycling the dropped step buffer.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn update_vs_plan(
    vs_plan: &mut Option<VsPlanCache>,
    vs_scratch: &mut VsFastScratch,
    kernel: &VsFastKernel,
    uniforms: &[f32],
    pid: u32,
    vs_uniform_gen: u64,
    inst_attr_mask: u64,
) {
    let plan_key = (pid, vs_uniform_gen, inst_attr_mask);
    if vs_plan.as_ref().map(|cache| cache.key) == Some(plan_key) {
        return;
    }
    let previous = vs_plan.take().map(|cache| cache.plan);
    vs_scratch.recycle(previous);
    *vs_plan = kernel
        .prepare_with_scratch(vs_scratch, uniforms, inst_attr_mask)
        .map(|plan| VsPlanCache {
            key: plan_key,
            plan,
        });
}

#[derive(Clone, Debug)]
pub(super) struct ProgramObject {
    pub(super) attached: Vec<u32>,
    pub(super) bound_attribs: Vec<(String, u32)>,
    pub(super) linked: bool,
    pub(super) log: String,
    pub(super) compiled: Option<Box<CompiledProgram>>,
    /// Fragment kernel recognized once at link time, so a draw skips re-recognition.
    pub(super) fast_kernel: Option<Box<NativeFragKernel>>,
    /// Vertex kernel recognized once at link time, so a draw skips re-recognition.
    pub(super) vs_fast: Option<VsFastKernel>,
    pub(super) locations: Box<[UniformLocationEntry]>,
    /// Uniform location and uniform block names, packed and sorted for binary search.
    pub(super) slab: StringSlab,
    pub(super) vs_uniforms: Box<[f32]>,
    pub(super) fs_uniforms: Box<[f32]>,
    /// Bit `slot` marks a vertex-stage uniform slot the compiled VS reads, including every
    /// element a dynamic `LoadUniformIndexed` can select, sized to `vs_uniforms`.
    pub(super) vs_uniform_mask: Box<[u64]>,
    /// True when the vertex stage reads a uniform-block member, so a block sync may change it.
    pub(super) vs_reads_uniform_block: bool,
    /// Vertex-stage sampler unit per slot; a slot index is that stage's own linked slot.
    pub(super) vs_sampler_units: Box<[u32; MAX_SAMPLERS]>,
    /// Fragment-stage sampler unit per slot, kept apart so equal slot indices never collide.
    pub(super) fs_sampler_units: Box<[u32; MAX_SAMPLERS]>,
    /// Vertex-stage sampler slots this program reads, so a draw skips the unused ones.
    pub(super) vs_sampler_slots: Box<[u8]>,
    /// Fragment-stage sampler slots this program reads, so a draw skips the unused ones.
    pub(super) fs_sampler_slots: Box<[u8]>,
    /// Texture target of each `vs_sampler_slots` entry, so a draw reads the matching binding.
    pub(super) vs_sampler_targets: Box<[TextureTarget]>,
    /// Texture target of each `fs_sampler_slots` entry, so a draw reads the matching binding.
    pub(super) fs_sampler_targets: Box<[TextureTarget]>,
    /// Sampler type class of each `vs_sampler_slots` entry for draw-time type validation.
    pub(super) vs_sampler_classes: Box<[SamplerTypeClass]>,
    /// Sampler type class of each `fs_sampler_slots` entry for draw-time type validation.
    pub(super) fs_sampler_classes: Box<[SamplerTypeClass]>,
    pub(super) block_bindings: Box<[u32]>,
    /// Padded std140 byte size per active uniform block, indexed like `block_bindings`.
    pub(super) block_data_sizes: Box<[u32]>,
    /// UBO generation this program's stage uniforms were last copied from.
    pub(super) ubo_sync_generation: u64,
    /// Bumped whenever a stage uniform value changes or the program re-links, so a draw can
    /// reuse the previous `ShaderVm::init_draw` when both program and generation match.
    pub(super) uniform_gen: u64,
    /// Bumped only when a uniform value the vertex stage reads changes or the program re-links,
    /// so a fragment-only uniform write keeps the VS clip cache and folded plan valid.
    pub(super) vs_uniform_gen: u64,
    /// `vs_uniform_gen` at the last draw, so a clip-cache key is skipped while VS uniforms
    /// animate, while a fragment-only uniform change still reuses a cached stream.
    pub(super) clip_cache_gen: u64,
    /// Draw identity and buffer versions of the last clip-cache probe.
    pub(super) clip_probe_valid: bool,
    pub(super) clip_probe_id: u64,
    pub(super) clip_probe_sig: u64,
    /// True when the same draw's buffer versions changed on consecutive draws.
    pub(super) clip_probe_changed: bool,
    /// Global buffer-write generation when `clip_probe_sig` was computed.
    pub(super) clip_probe_buf_gen: u64,
    /// Cached 128-bit clip key and the inputs it was built from.
    pub(super) clip_key_valid: bool,
    pub(super) clip_key: u128,
    pub(super) clip_key_probe_id: u64,
    pub(super) clip_key_probe_sig: u64,
    /// `vs_uniform_gen` the cached clip key was built for.
    pub(super) clip_key_uniform_gen: u64,
    pub(super) clip_key_link_gen: u64,
    pub(super) clip_key_indices_gen: u64,
    /// True when no draw-level op writes a register `ShaderVm::init_draw` fills, so the
    /// register file still holds this shader's constants, uniforms and setup results.
    pub(super) vs_setup_stable: bool,
    /// Fragment uniform slots whose value gates a branch, ascending; empty for a shader with
    /// no such gate, so a draw pays nothing for specialization.
    pub(super) fs_branch_slots: Box<[u32]>,
    /// Post-link fragment IR, kept only when `fs_branch_slots` is non-empty.
    pub(super) fs_spec_source: Option<Box<RawShader>>,
    /// Specializations keyed by `fs_branch_slots`, oldest evicted at `MAX_FS_SPEC_VARIANTS`.
    pub(super) fs_spec_cache: Vec<FsSpecVariant>,
    /// Set by `delete_program`; a deleted program stays usable while it is current.
    pub(super) deleted: bool,
    /// Pending `transformFeedbackVaryings` names, applied at the next successful link.
    pub(super) pending_tf_varyings: Vec<String>,
    /// Pending `TRANSFORM_FEEDBACK_BUFFER_MODE` value.
    pub(super) pending_tf_mode: u32,
    /// Linked transform-feedback capture layout, `None` before a successful link.
    pub(super) tf_layout: Option<TfLayout>,
}

impl ProgramObject {
    pub(super) fn new() -> Self {
        Self {
            attached: Vec::new(),
            bound_attribs: Vec::new(),
            linked: false,
            log: String::new(),
            compiled: None,
            fast_kernel: None,
            vs_fast: None,
            locations: Box::new([]),
            slab: StringSlab::default(),
            vs_uniforms: Box::new([]),
            fs_uniforms: Box::new([]),
            vs_uniform_mask: Box::new([]),
            vs_reads_uniform_block: false,
            vs_sampler_units: Box::new([0; MAX_SAMPLERS]),
            fs_sampler_units: Box::new([0; MAX_SAMPLERS]),
            vs_sampler_slots: Box::new([]),
            fs_sampler_slots: Box::new([]),
            vs_sampler_targets: Box::new([]),
            fs_sampler_targets: Box::new([]),
            vs_sampler_classes: Box::new([]),
            fs_sampler_classes: Box::new([]),
            block_bindings: Box::new([]),
            block_data_sizes: Box::new([]),
            ubo_sync_generation: 0,
            uniform_gen: 0,
            vs_uniform_gen: 0,
            clip_cache_gen: u64::MAX,
            clip_probe_valid: false,
            clip_probe_id: 0,
            clip_probe_sig: 0,
            clip_probe_changed: false,
            clip_probe_buf_gen: 0,
            clip_key_valid: false,
            clip_key: 0,
            clip_key_probe_id: 0,
            clip_key_probe_sig: 0,
            clip_key_uniform_gen: 0,
            clip_key_link_gen: 0,
            clip_key_indices_gen: 0,
            vs_setup_stable: false,
            fs_branch_slots: Box::new([]),
            fs_spec_source: None,
            fs_spec_cache: Vec::new(),
            deleted: false,
            pending_tf_varyings: Vec::new(),
            pending_tf_mode: constants::INTERLEAVED_ATTRIBS,
            tf_layout: None,
        }
    }

    /// True when `slot` is a vertex-stage uniform slot the compiled VS reads. A slot past the
    /// mask is treated as read so an unexpected index stays conservative.
    pub(super) fn vs_reads_slot(&self, slot: usize) -> bool {
        match self.vs_uniform_mask.get(slot >> 6) {
            Some(word) => (*word >> (slot & 63)) & 1 != 0,
            None => !self.vs_uniform_mask.is_empty(),
        }
    }
}

// A program lives behind a `Box`, so a registry bucket holds one pointer, not the whole object.
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<Box<ProgramObject>>() <= 4);

/// Linked and optimized stages handed from `build_linked_stages` to the commit helper, boxed so
/// the value never lives on `link_program`'s stack frame.
pub(super) struct LinkedStages {
    pub(super) compiled: Box<CompiledProgram>,
    pub(super) fast_kernel: Option<Box<NativeFragKernel>>,
    pub(super) vs_fast: Option<VsFastKernel>,
    pub(super) vs_uniform_mask: Box<[u64]>,
    pub(super) vs_reads_uniform_block: bool,
    pub(super) fs_branch_slots: Box<[u32]>,
    pub(super) fs_spec_source: Option<Box<RawShader>>,
    pub(super) vs_setup_stable: bool,
    pub(super) tf_layout: TfLayout,
}

/// Consumes each attached shader's raw IR, re-parsing when a later link needs it again.
#[inline(never)]
pub(super) fn take_stage_raws(
    shaders: &mut IdMap<ShaderObject>,
    attached: &[u32],
    api: GlApi,
    supported: ShaderExtensions,
    memory_bytes: usize,
    max_memory_bytes: usize,
) -> (Option<Box<RawShader>>, Option<Box<RawShader>>, bool) {
    let mut vs = None;
    let mut fs = None;
    let mut over_budget = false;
    for &sid in attached {
        let Some(shader) = shaders.get_mut(&sid) else {
            continue;
        };
        if !shader.compiled {
            continue;
        }
        // A second link re-parses the packed source instead of retaining the IR twice.
        let raw = match shader.raw.take() {
            Some(raw) => Some(raw),
            None => match shader.reparse(api, supported) {
                Some(raw) => {
                    // The recompiled IR is transient, so refuse it before it passes the cap.
                    if memory_bytes.saturating_add(raw_shader_bytes(&raw)) > max_memory_bytes {
                        over_budget = true;
                        break;
                    }
                    Some(Box::new(raw))
                }
                None => None,
            },
        };
        match shader.stage {
            constants::VERTEX_SHADER => vs = raw,
            constants::FRAGMENT_SHADER => fs = raw,
            _ => {}
        }
    }
    (vs, fs, over_budget)
}

/// Recognizes and boxes the fragment kernel so its value never lands on the caller's stack.
#[inline(never)]
pub(super) fn boxed_fast_kernel(program: &CompiledProgram) -> Option<Box<NativeFragKernel>> {
    crate::raster::recognize_fast_kernel(program, true, true).map(Box::new)
}

/// Detects the folded vertex kernel in its own frame, keeping its SIMD register use off links.
#[inline(never)]
pub(super) fn detect_vs_fast(vs: &CompiledShader) -> Option<VsFastKernel> {
    VsFastKernel::detect(vs)
}

/// Links two stages and returns the result boxed so the caller keeps no large local.
#[inline(never)]
#[allow(clippy::boxed_local)]
pub(super) fn link_stages_boxed(
    vs: Box<RawShader>,
    fs: Box<RawShader>,
    bound: &[(String, u32)],
    tf_varyings: &[String],
) -> Result<Box<LinkedProgram>, String> {
    link::link_raw_capturing(*vs, *fs, bound, tf_varyings).map(Box::new)
}

/// Clones a stage IR onto the heap for draw-time specialization.
#[inline(never)]
pub(super) fn boxed_raw_clone(raw: &RawShader) -> Box<RawShader> {
    Box::new(raw.clone())
}

/// Optimizes both linked stages into a boxed `CompiledProgram`.
#[inline(never)]
pub(super) fn build_compiled_program(
    linked: Box<LinkedProgram>,
    compact_varyings: bool,
) -> Result<Box<CompiledProgram>, String> {
    let LinkedProgram {
        mut vs,
        fs,
        attributes,
        uniforms,
        varyings,
        mut total_varying_slots,
        vs_uniform_f32s,
        fs_uniform_f32s,
        mut flat_varying_mask,
    } = *linked;
    let mut fs = opt::optimize_and_verify(fs)?;
    if compact_varyings {
        link::compact_live_varying_slots(
            &mut vs,
            &mut fs,
            &mut total_varying_slots,
            &mut flat_varying_mask,
        );
    }
    let vs = opt::optimize_and_verify(vs)?;
    Ok(Box::new(CompiledProgram {
        vs,
        fs,
        attributes,
        uniforms,
        varyings,
        total_varying_slots,
        vs_uniform_f32s,
        fs_uniform_f32s,
        flat_varying_mask,
    }))
}

/// Clears the vertex output registers a shader may leave unwritten at the start of every batch.
/// Transform feedback reads unwritten outputs as zero; zeroing the source registers that the
/// final stores read keeps stale register-file values from earlier draws or lanes.
#[inline(never)]
pub(super) fn zero_tf_vertex_outputs(vs: &mut CompiledShader) {
    let num_regs = vs.num_regs;
    if num_regs == 0 {
        return;
    }
    let mut pinned = vec![false; num_regs];
    for &(reg, _) in &vs.const_inits {
        if let Some(slot) = pinned.get_mut(usize::from(reg)) {
            *slot = true;
        }
    }
    for &(reg, _) in &vs.uniform_inits {
        if let Some(slot) = pinned.get_mut(usize::from(reg)) {
            *slot = true;
        }
    }
    for op in &vs.setup_ops {
        op.for_each_write(|reg| {
            if let Some(slot) = pinned.get_mut(usize::from(reg)) {
                *slot = true;
            }
        });
    }
    let mut seen = vec![false; num_regs];
    let mut targets = Vec::new();
    for op in &vs.ops {
        let mut mark = |reg: u16| {
            let index = usize::from(reg);
            if !pinned[index] && !seen[index] {
                seen[index] = true;
                targets.push(reg);
            }
        };
        match *op {
            Op::StoreOutput { src, .. } => mark(src),
            Op::VecStoreOutput { src, count, .. } => {
                for offset in 0..u16::from(count) {
                    mark(src.wrapping_add(offset));
                }
            }
            _ => {}
        }
    }
    if targets.is_empty() {
        return;
    }
    let zero_index = if let Some(index) = vs.const_pool.iter().position(|bits| *bits == 0) {
        index
    } else {
        let index = vs.const_pool.len();
        vs.const_pool.push(0);
        index
    };
    let Ok(zero_index) = u16::try_from(zero_index) else {
        return;
    };
    let shift = targets.len() as u32;
    let mut ops = Vec::with_capacity(vs.ops.len() + targets.len());
    for reg in targets {
        ops.push(Op::LoadConst {
            dst: reg,
            idx: zero_index,
        });
    }
    for mut op in core::mem::take(&mut vs.ops) {
        match &mut op {
            Op::Jump { target } | Op::LoopEnd { target } => *target = target.saturating_add(shift),
            Op::LoopPush { exit, .. } | Op::LoopLt { exit, .. } | Op::LoopLtAnd { exit, .. } => {
                *exit = exit.saturating_add(shift)
            }
            Op::MaskPush { skip, .. }
            | Op::IfCmp { skip, .. }
            | Op::MaskElse { skip }
            | Op::ExitIf { skip, .. }
            | Op::ExitIfCmp { skip, .. }
            | Op::EndIfExit { skip, .. } => *skip = skip.saturating_add(shift),
            _ => {}
        }
        ops.push(op);
    }
    vs.ops = ops;
}

/// Drops declared vertex attributes that no surviving op reads; declaration-only loads are dead.
#[inline(never)]
pub(super) fn filter_active_attributes(vs: &RawShader, attributes: &mut Vec<link::LinkedAttrib>) {
    let live = opt::live_registers(&vs.ops, usize::from(vs.num_regs));
    let mut loaded = 0u64;
    let mut mark = |slot: u16| {
        if slot < 64 {
            loaded |= 1u64 << slot;
        }
    };
    for op in &vs.ops {
        match *op {
            Op::LoadInput { dst, slot } if live.get(dst as usize).copied().unwrap_or(false) => {
                mark(slot);
            }
            Op::VecLoadInput { dst, slot, count } => {
                for offset in 0..u16::from(count) {
                    let reg = dst.saturating_add(offset);
                    if live.get(reg as usize).copied().unwrap_or(false) {
                        mark(slot.saturating_add(offset));
                    }
                }
            }
            _ => {}
        }
    }
    attributes.retain(|attrib| {
        if attrib.builtin {
            return true;
        }
        let start = attrib.vs_slot;
        let count = attrib.ty.scalar_count() as u16;
        (0..count).any(|offset| {
            let slot = start.saturating_add(offset);
            slot < 64 && loaded & (1u64 << slot) != 0
        })
    });
}

/// Links, optimizes and recognizes kernels for both stages in one outlined frame.
#[inline(never)]
pub(super) fn build_linked_stages(
    vs: Box<RawShader>,
    fs: Box<RawShader>,
    bound: &[(String, u32)],
    tf_varyings: &[String],
    tf_mode: TfBufferMode,
) -> Result<Box<LinkedStages>, String> {
    let mut linked = link_stages_boxed(vs, fs, bound, tf_varyings)?;
    filter_active_attributes(&linked.vs, &mut linked.attributes);
    let tf_layout = resolve_tf_layout(tf_varyings, tf_mode, &linked.varyings)?;
    // The post-varying-remap fragment IR is the one specialization must start from, and the
    // optimizer consumes it, so keep a copy only when a gate makes one worth keeping.
    let fs_branch_slots = fs_spec_slots(&linked.fs, &linked.uniforms, linked.fs_uniform_f32s);
    let fs_spec_source = if fs_branch_slots.is_empty() {
        None
    } else {
        Some(boxed_raw_clone(&linked.fs))
    };
    let compact_varyings = tf_layout.varyings.is_empty() && fs_spec_source.is_none();
    let mut compiled = build_compiled_program(linked, compact_varyings)?;
    if !tf_layout.varyings.is_empty() {
        zero_tf_vertex_outputs(&mut compiled.vs);
    }
    let vs_setup_stable = setup_state_stable(&compiled.vs);
    // Recognize before compaction empties the wide op stream this walks; discard tapes cache.
    let fast_kernel = boxed_fast_kernel(&compiled);
    let vs_fast = detect_vs_fast(&compiled.vs);
    let vs_uniform_mask =
        collect_vs_uniform_mask(&compiled.vs, usize::from(compiled.vs_uniform_f32s));
    let vs_reads_uniform_block = compiled
        .uniforms
        .iter()
        .any(|uniform| uniform.block_name.is_some() && uniform.vs_offset.is_some());
    // The link tables and slab now own every name the stage reflection duplicated.
    compiled.vs.compact_for_program();
    compiled.fs.compact_for_program();
    Ok(Box::new(LinkedStages {
        compiled,
        fast_kernel,
        vs_fast,
        vs_uniform_mask,
        vs_reads_uniform_block,
        fs_branch_slots,
        fs_spec_source,
        vs_setup_stable,
        tf_layout,
    }))
}

/// Bit `slot` marks a vertex-stage uniform slot the compiled VS reads, including every slot
/// a dynamic `LoadUniformIndexed` can select, so a write to any of them invalidates VS output.
#[inline(never)]
pub(super) fn collect_vs_uniform_mask(vs: &CompiledShader, slots: usize) -> Box<[u64]> {
    let mut mask = vec![0u64; slots.div_ceil(64)].into_boxed_slice();
    let mut mark = |slot: usize| {
        if slot < slots {
            if let Some(word) = mask.get_mut(slot >> 6) {
                *word |= 1u64 << (slot & 63);
            }
        }
    };
    for &(_, slot) in &vs.uniform_inits {
        mark(slot as usize);
    }
    for op in vs.setup_ops.iter().chain(vs.ops.iter()) {
        if let Op::LoadUniformIndexed {
            base, stride, len, ..
        } = *op
        {
            let base = base as usize;
            let span = (len as usize).saturating_mul((stride as usize).max(1));
            for slot in base..base.saturating_add(span) {
                mark(slot);
            }
        }
    }
    mask
}

/// Resolves each stage's sampler slot targets from the linked uniform table.
#[inline(never)]
pub(super) fn build_stage_targets(
    compiled: &CompiledProgram,
) -> ([TextureTarget; MAX_SAMPLERS], [TextureTarget; MAX_SAMPLERS]) {
    let mut vs_targets = [TextureTarget::Tex2D; MAX_SAMPLERS];
    let mut fs_targets = [TextureTarget::Tex2D; MAX_SAMPLERS];
    for uniform in &compiled.uniforms {
        if !uniform.ty.is_sampler() {
            continue;
        }
        let target = sampler_texture_target(uniform.ty);
        for index in 0..uniform.array_len.max(1) {
            let element = index as u8;
            if let Some(base) = uniform.vs_sampler {
                let slot = base.wrapping_add(element) as usize;
                if let Some(entry) = vs_targets.get_mut(slot) {
                    *entry = target;
                }
            }
            if let Some(base) = uniform.fs_sampler {
                let slot = base.wrapping_add(element) as usize;
                if let Some(entry) = fs_targets.get_mut(slot) {
                    *entry = target;
                }
            }
        }
    }
    (vs_targets, fs_targets)
}

/// Reads the previous program's byte size, uniform generation, and deletion flag.
#[inline(never)]
pub(super) fn previous_program_state(
    programs: &IdMap<Box<ProgramObject>>,
    prog: u32,
) -> (usize, u64, bool) {
    let previous = programs.get(&prog).expect("program");
    (
        program_bytes(previous),
        previous.uniform_gen,
        previous.deleted,
    )
}

/// Replaces one program object and returns its committed byte size.
#[inline(never)]
pub(super) fn commit_program(
    programs: &mut IdMap<Box<ProgramObject>>,
    prog: u32,
    candidate: Box<ProgramObject>,
) -> usize {
    if let Some(program) = programs.get_mut(&prog) {
        *program = candidate;
    }
    programs
        .get(&prog)
        .map_or(0, |program| program_bytes(program))
}

/// Builds, prices and commits a linked `ProgramObject` without holding it on `link_program`.
#[inline(never)]
#[allow(clippy::boxed_local)]
pub(super) fn build_and_commit_program(
    programs: &mut IdMap<Box<ProgramObject>>,
    prog: u32,
    attached: Vec<u32>,
    bound: Vec<(String, u32)>,
    stages: Box<LinkedStages>,
    memory_bytes: usize,
    max_memory_bytes: usize,
) -> Result<(usize, usize), String> {
    let LinkedStages {
        compiled,
        fast_kernel,
        vs_fast,
        vs_uniform_mask,
        vs_reads_uniform_block,
        fs_branch_slots,
        fs_spec_source,
        vs_setup_stable,
        tf_layout,
    } = *stages;
    let vs_uniform_f32s = compiled.vs_uniform_f32s;
    let fs_uniform_f32s = compiled.fs_uniform_f32s;
    let (locations, slab) = build_locations(&compiled);
    // Each stage keeps its own slot table: a vertex-stage `sampler2DArray` on slot 0 and a
    // fragment-stage `sampler2D` on slot 0 are different units, not one shared slot.
    let (vs_targets, fs_targets) = build_stage_targets(&compiled);
    let (vs_sampler_slots, vs_sampler_targets, vs_sampler_classes) =
        collect_stage_slots(&locations, &vs_targets, |entry| entry.vs_sampler_slot);
    let (fs_sampler_slots, fs_sampler_targets, fs_sampler_classes) =
        collect_stage_slots(&locations, &fs_targets, |entry| entry.fs_sampler_slot);
    let block_count = slab.block_count();
    let mut block_data_sizes = vec![0u32; block_count];
    for uniform in &compiled.uniforms {
        let Some(block) = &uniform.block_name else {
            continue;
        };
        let index = slab.block_index(block) as usize;
        if let Some(slot) = block_data_sizes.get_mut(index) {
            *slot = uniform.block_data_size;
        }
    }
    let (old_total, previous_gen, deleted) = previous_program_state(programs, prog);
    let (pending_tf_varyings, pending_tf_mode) = programs
        .get(&prog)
        .map(|program| (program.pending_tf_varyings.clone(), program.pending_tf_mode))
        .unwrap_or_else(|| (Vec::new(), constants::INTERLEAVED_ATTRIBS));
    let uniform_gen = previous_gen.wrapping_add(1);
    // Price the candidate with the same helper that prices the committed object.
    let mut candidate = Box::new(ProgramObject {
        attached,
        bound_attribs: bound,
        linked: true,
        log: String::new(),
        compiled: Some(compiled),
        fast_kernel,
        vs_fast,
        locations: locations.into_boxed_slice(),
        slab,
        vs_uniforms: vec![0.0; vs_uniform_f32s as usize].into_boxed_slice(),
        fs_uniforms: vec![0.0; fs_uniform_f32s as usize].into_boxed_slice(),
        vs_uniform_mask,
        vs_reads_uniform_block,
        vs_sampler_units: Box::new([0; MAX_SAMPLERS]),
        fs_sampler_units: Box::new([0; MAX_SAMPLERS]),
        vs_sampler_slots: vs_sampler_slots.into_boxed_slice(),
        fs_sampler_slots: fs_sampler_slots.into_boxed_slice(),
        vs_sampler_targets: vs_sampler_targets.into_boxed_slice(),
        fs_sampler_targets: fs_sampler_targets.into_boxed_slice(),
        vs_sampler_classes: vs_sampler_classes.into_boxed_slice(),
        fs_sampler_classes: fs_sampler_classes.into_boxed_slice(),
        block_bindings: vec![0; block_count].into_boxed_slice(),
        block_data_sizes: block_data_sizes.into_boxed_slice(),
        ubo_sync_generation: 0,
        uniform_gen,
        vs_uniform_gen: uniform_gen,
        clip_cache_gen: u64::MAX,
        clip_probe_valid: false,
        clip_probe_id: 0,
        clip_probe_sig: 0,
        clip_probe_changed: false,
        clip_probe_buf_gen: 0,
        clip_key_valid: false,
        clip_key: 0,
        clip_key_probe_id: 0,
        clip_key_probe_sig: 0,
        clip_key_uniform_gen: 0,
        clip_key_link_gen: 0,
        clip_key_indices_gen: 0,
        vs_setup_stable,
        fs_branch_slots,
        fs_spec_source,
        fs_spec_cache: Vec::new(),
        deleted,
        pending_tf_varyings,
        pending_tf_mode,
        tf_layout: Some(tf_layout),
    });
    let mut new_total = program_bytes(&candidate);
    if memory_bytes
        .saturating_sub(old_total)
        .saturating_add(new_total)
        > max_memory_bytes
    {
        // The specialization IR is optional: drop it before refusing a link that fit before.
        candidate.fs_branch_slots = Box::new([]);
        candidate.fs_spec_source = None;
        new_total = program_bytes(&candidate);
    }
    if memory_bytes
        .saturating_sub(old_total)
        .saturating_add(new_total)
        > max_memory_bytes
    {
        return Err(PROGRAM_OOM_LOG.to_string());
    }
    let actual = commit_program(programs, prog, candidate);
    Ok((old_total, actual))
}

#[derive(Clone, Debug)]
pub(super) struct RenderbufferObject {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) data: Vec<u8>,
    pub(super) is_float: bool,
    pub(super) is_depth: bool,
    pub(super) is_stencil: bool,
    /// True while every byte of `data` is still zero from storage allocation.
    pub(super) zeroed: bool,
    /// `glRenderbufferStorageMultisample` sample count; `0` for a single-sample store.
    pub(super) samples: u32,
    /// Internal format the store was specified with, reported by `getRenderbufferParameter`.
    pub(super) internal_fmt: u32,
    /// True once `bindRenderbuffer` has bound this renderbuffer at least once.
    pub(super) ever_bound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Attachment {
    /// `layer` is `0` for a 2D/cube attachment and the image index for an array/3D one.
    Texture {
        id: u32,
        level: i32,
        face: usize,
        layer: usize,
    },
    Renderbuffer {
        id: u32,
    },
}

/// `READ_BUFFER` selection. `Default` is distinct from `None`, because `readBuffer(NONE)`
/// disables every read path while an unset selection reads the first color attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadBuffer {
    /// `readBuffer` was never called; the first color attachment is read.
    Default,
    /// `readBuffer(NONE)`: every read raises `INVALID_OPERATION`.
    None,
    /// `readBuffer(COLOR_ATTACHMENTi)`.
    Attachment(usize),
}

/// Dirty bit for one color plane; color plane `index` uses bit `index`.
pub(super) const FBO_DEPTH_DIRTY_BIT: u8 = 1 << MAX_MRT_OUTPUTS;
pub(super) const FBO_STENCIL_DIRTY_BIT: u8 = 1 << (MAX_MRT_OUTPUTS + 1);

/// `cap_bits` flags for the caps the draw-state refresh reads.
pub(super) const CAP_DEPTH_TEST: u16 = 1 << 0;
pub(super) const CAP_STENCIL_TEST: u16 = 1 << 1;
pub(super) const CAP_BLEND: u16 = 1 << 2;
pub(super) const CAP_CULL_FACE: u16 = 1 << 3;
pub(super) const CAP_SCISSOR_TEST: u16 = 1 << 4;
pub(super) const CAP_POLYGON_OFFSET_FILL: u16 = 1 << 5;

#[derive(Clone, Debug)]
pub(super) struct FramebufferObject {
    pub(super) colors: [Option<Attachment>; MAX_MRT_OUTPUTS],
    pub(super) depth: Option<Attachment>,
    pub(super) stencil: Option<Attachment>,
    pub(super) target: RenderTarget,
    /// Extra multisample slices when the attachments are multisampled; empty otherwise.
    pub(super) msaa_slices: Vec<RenderTarget>,
    pub(super) draw_buffers: [Option<usize>; MAX_MRT_OUTPUTS],
    pub(super) read_buffer: ReadBuffer,
    /// True once the caller set `drawBuffers`, so a refresh keeps the mapping.
    pub(super) draw_buffers_explicit: bool,
    /// Color planes (bits 0..4), depth, and stencil written since their last upload.
    pub(super) fbo_dirty_mask: u8,
    /// True while `id` sits in `GlContext::dirty_fbos` for a dirty texture attachment.
    pub(super) dirty_listed: bool,
    /// True when `target` was dropped to free memory and must be rebuilt from its attachments.
    pub(super) target_evicted: bool,
    /// True when a shared texture or renderbuffer was written by another FBO since hydration.
    pub(super) attachments_stale: bool,
    /// Monotonic stamp of the last bind or rebuild, so eviction drops the oldest target first.
    pub(super) last_use: u32,
}

impl FramebufferObject {
    /// Bytes retained by the shadow target and every extra multisample slice.
    pub(super) fn target_byte_size(&self) -> usize {
        self.target
            .byte_size()
            .saturating_add(self.msaa_slices.iter().map(RenderTarget::byte_size).sum())
    }

    pub(super) fn new() -> Self {
        let mut draw_buffers: [Option<usize>; MAX_MRT_OUTPUTS] = core::array::from_fn(|_| None);
        draw_buffers[0] = Some(0);
        Self {
            colors: core::array::from_fn(|_| None),
            depth: None,
            stencil: None,
            target: empty_target(),
            msaa_slices: Vec::new(),
            draw_buffers,
            read_buffer: ReadBuffer::Default,
            draw_buffers_explicit: false,
            fbo_dirty_mask: 0,
            dirty_listed: false,
            target_evicted: false,
            attachments_stale: false,
            last_use: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct UboBinding {
    pub(super) id: u32,
    pub(super) offset: usize,
    /// Range size for `bindBufferRange`; `None` means the live buffer length (`bindBufferBase`).
    pub(super) size: Option<usize>,
}

/// `PACK_*` row layout for one readback, priced before the output buffer is allocated.
#[derive(Clone, Copy, Debug)]
pub(super) struct PackLayout {
    /// Rows written, excluding `PACK_SKIP_ROWS`.
    pub(super) h: usize,
    /// Bytes of one contiguous output row, and the padded stride between output rows.
    pub(super) row_len: usize,
    pub(super) stride: usize,
    /// Total bytes the caller receives, including `PACK_SKIP_*` padding.
    pub(super) total: usize,
    pub(super) skip_rows: usize,
    pub(super) skip_pixels: usize,
}

impl PackLayout {
    /// True when the rows land contiguously, so a tight buffer is already the result.
    pub(super) fn is_tight(&self) -> bool {
        self.skip_rows == 0 && self.skip_pixels == 0 && self.stride == self.row_len
    }
}

#[inline(never)]
pub(super) fn empty_target() -> RenderTarget {
    RenderTarget::empty()
}

/// Resets one color plane to the zeroed storage a fresh target allocates.
pub(super) fn zero_color_plane(plane: &mut ColorPlane) {
    match plane {
        ColorPlane::Rgba8(buf) => buf.bytes.fill(0),
        ColorPlane::Rgba32F(buf) => Rc::make_mut(buf).fill(0.0),
    }
}

/// Copies a dirty writer's color plane directly, returning false when formats differ.
#[inline(never)]
pub(super) fn copy_color_plane_into(dst: &mut ColorPlane, src: &ColorPlane, reuse: bool) -> bool {
    match (dst, src) {
        (ColorPlane::Rgba8(d), ColorPlane::Rgba8(s)) => {
            let count = d.bytes.len().min(s.bytes.len());
            d.bytes[..count].copy_from_slice(&s.bytes[..count]);
            if reuse && count < d.bytes.len() {
                d.bytes[count..].fill(0);
            }
            true
        }
        (ColorPlane::Rgba32F(d), ColorPlane::Rgba32F(s)) => {
            let d = Rc::make_mut(d);
            let count = d.len().min(s.len());
            d[..count].copy_from_slice(&s[..count]);
            if reuse && count < d.len() {
                d[count..].fill(0.0);
            }
            true
        }
        _ => false,
    }
}

/// Copies a dirty writer's depth plane directly into the hydrating target plane.
#[inline(never)]
pub(super) fn copy_depth_plane_into(dst: &mut [f32], src: &[f32], reuse: bool) {
    let count = dst.len().min(src.len());
    dst[..count].copy_from_slice(&src[..count]);
    if reuse && count < dst.len() {
        dst[count..].fill(1.0);
    }
}

/// Copies a dirty writer's stencil plane directly into the hydrating target plane.
#[inline(never)]
pub(super) fn copy_stencil_plane_into(dst: &mut [u8], src: &[u8], reuse: bool) {
    let count = dst.len().min(src.len());
    dst[..count].copy_from_slice(&src[..count]);
    if reuse && count < dst.len() {
        dst[count..].fill(0);
    }
}

pub(super) fn target_byte_estimate(width: u32, height: u32, depth: bool, stencil: bool) -> usize {
    target_byte_estimate_with_bpp(width, height, 4, depth, stencil)
}

pub(super) fn target_byte_estimate_with_bpp(
    width: u32,
    height: u32,
    color_bpp: usize,
    depth: bool,
    stencil: bool,
) -> usize {
    let pixels = (width as usize).saturating_mul(height as usize);
    let color = pixels.saturating_mul(color_bpp);
    let depth_bytes = if depth { pixels.saturating_mul(4) } else { 0 };
    let stencil_bytes = if stencil { pixels } else { 0 };
    color
        .saturating_add(depth_bytes)
        .saturating_add(stencil_bytes)
}

/// Repeatedly 2x2 box-filters a straight RGBA8 buffer until both edges are at most 512,
/// preserving the aspect ratio. Each halving averages the four source texels it covers.
pub(super) fn box_downsample_rgba(width: u32, height: u32, src: &[u8]) -> (u32, u32, Vec<u8>) {
    let (mut cw, mut ch) = (width as usize, height as usize);
    let mut cur = src.to_vec();
    while cw.max(ch) > 512 && cw > 0 && ch > 0 {
        let nw = (cw / 2).max(1);
        let nh = (ch / 2).max(1);
        let mut out = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            let y0 = (y * 2).min(ch - 1);
            let y1 = (y * 2 + 1).min(ch - 1);
            for x in 0..nw {
                let x0 = (x * 2).min(cw - 1);
                let x1 = (x * 2 + 1).min(cw - 1);
                let mut acc = [0u32; 4];
                for (sx, sy) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                    let at = (sy * cw + sx) * 4;
                    for (sum, &byte) in acc.iter_mut().zip(&cur[at..at + 4]) {
                        *sum += u32::from(byte);
                    }
                }
                let at = (y * nw + x) * 4;
                for (slot, sum) in out[at..at + 4].iter_mut().zip(acc) {
                    *slot = ((sum + 2) / 4) as u8;
                }
            }
        }
        cur = out;
        cw = nw;
        ch = nh;
    }
    (cw as u32, ch as u32, cur)
}

/// `floor(log2(max_dim)) + 1`, the maximum mip levels a `max_dim`-sized texture may declare.
pub(super) fn max_mip_levels(max_dim: u32) -> usize {
    if max_dim == 0 {
        return 1;
    }
    (u32::BITS - max_dim.leading_zeros()) as usize
}

/// True for color internal formats that need RGBA32F storage instead of RGBA8, so channel
/// precision above 8 bits or integer ranges survive. Shared by renderbuffers and FBOs.
pub(super) fn is_wide_color_internal_format(internal_fmt: u32) -> bool {
    matches!(
        internal_fmt,
        constants::RGBA16F
            | constants::RGBA32F
            | constants::R16F
            | constants::R32F
            | constants::RG16F
            | constants::RG32F
            | constants::RGB16F
            | constants::RGB32F
            | constants::R11F_G11F_B10F
            | constants::RGB9_E5
            | constants::R8_SNORM
            | constants::RG8_SNORM
            | constants::RGBA8_SNORM
            | constants::RGB10_A2
            | constants::RGB10_A2UI
            | constants::R8I
            | constants::R8UI
            | constants::R16I
            | constants::R16UI
            | constants::R32I
            | constants::R32UI
            | constants::RG8I
            | constants::RG8UI
            | constants::RG16I
            | constants::RG16UI
            | constants::RG32I
            | constants::RG32UI
            | constants::RGB8I
            | constants::RGB8UI
            | constants::RGB16I
            | constants::RGB16UI
            | constants::RGB32I
            | constants::RGB32UI
            | constants::RGBA8I
            | constants::RGBA8UI
            | constants::RGBA16I
            | constants::RGBA16UI
            | constants::RGBA32I
            | constants::RGBA32UI
    )
}

/// `(is_float, is_depth, is_stencil, bytes_per_pixel)` for a renderbuffer internal format.
pub(super) fn renderbuffer_format(internal_fmt: u32) -> Option<(bool, bool, bool, usize)> {
    let is_depth = matches!(
        internal_fmt,
        constants::DEPTH_COMPONENT16
            | constants::DEPTH_COMPONENT24
            | constants::DEPTH_COMPONENT32F
            | constants::DEPTH24_STENCIL8
            | constants::DEPTH32F_STENCIL8
            | constants::DEPTH_STENCIL
    );
    let is_stencil = matches!(
        internal_fmt,
        constants::STENCIL_INDEX8
            | constants::DEPTH24_STENCIL8
            | constants::DEPTH32F_STENCIL8
            | constants::DEPTH_STENCIL
    );
    let is_wide = is_wide_color_internal_format(internal_fmt);
    let is_color = matches!(
        internal_fmt,
        constants::RGBA8
            | constants::RGB8
            | constants::RGB565
            | constants::RGBA4
            | constants::RGB5_A1
            | constants::SRGB8_ALPHA8
            | constants::R8
            | constants::RG8
    );
    if !(is_color || is_wide || is_depth || is_stencil) {
        return None;
    }
    let bytes = if is_depth {
        4
    } else if is_wide {
        16
    } else if is_stencil {
        1
    } else {
        4
    };
    Some((is_wide, is_depth, is_stencil, bytes))
}

/// Heap bytes retained by one stage's reflection tables, including every owned name.
pub(super) fn reflection_bytes(reflection: &ShaderReflection) -> usize {
    let attributes = reflection.attributes.capacity() * size_of::<AttribDesc>()
        + reflection
            .attributes
            .iter()
            .map(|attrib| attrib.name.len())
            .sum::<usize>();
    let uniforms = reflection.uniforms.capacity() * size_of::<UniformDesc>()
        + reflection
            .uniforms
            .iter()
            .map(|uniform| {
                uniform.name.len()
                    + uniform
                        .block_name
                        .as_ref()
                        .map_or(0, |name| name.len() + size_of::<String>())
            })
            .sum::<usize>();
    let varyings = reflection.varyings.capacity() * size_of::<VaryingDesc>()
        + reflection
            .varyings
            .iter()
            .map(|varying| varying.name.len())
            .sum::<usize>();
    attributes + uniforms + varyings
}

/// Heap bytes retained by one boxed raw shader's opcode, initializer and reflection vectors.
pub(super) fn raw_shader_bytes(raw: &RawShader) -> usize {
    size_of::<RawShader>()
        + raw.ops.capacity() * size_of::<Op>()
        + raw.const_inits.capacity() * size_of::<(u16, f32)>()
        + raw.uniform_inits.capacity() * size_of::<(u16, u16)>()
        + reflection_bytes(&raw.reflection)
}

/// True when an op gates a subtree, so a constant condition can fold code away.
pub(super) fn is_branch_gate(op: &Op) -> bool {
    matches!(
        op,
        Op::MaskPush { .. }
            | Op::LoopPush { .. }
            | Op::ExitIf { .. }
            | Op::Select { .. }
            | Op::VecSelect { .. }
            | Op::IfCmp { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. }
            | Op::ExitIfCmp { .. }
    )
}

/// Branch uniform slots a draw can substitute exactly: each must be a scalar slot of a
/// default-block fragment uniform, never a sampler or a uniform-block member whose value a
/// draw copies from a buffer. A stage with no gate reports none, because `branch_uniform_slots`
/// also names uniforms that merely feed `Mul`/`Div` and keeping that IR is not worth its bytes.
pub(super) fn fs_spec_slots(
    fs: &RawShader,
    uniforms: &[link::LinkedUniform],
    uniform_f32s: u16,
) -> Box<[u32]> {
    if !fs
        .ops
        .iter()
        .any(|op| is_branch_gate(op) || matches!(op, crate::shader::ir::Op::Pow { .. }))
    {
        return Box::new([]);
    }
    let mut out = Vec::new();
    for slot in opt::branch_uniform_slots(fs) {
        if slot >= u32::from(uniform_f32s) {
            continue;
        }
        let owner = uniforms.iter().find(|uniform| {
            !uniform.ty.is_sampler()
                && uniform.fs_offset.is_some_and(|base| {
                    let count = uniform.ty.scalar_count() * uniform.array_len.max(1) as usize;
                    slot >= u32::from(base) && (slot as usize) < base as usize + count
                })
        });
        let Some(owner) = owner else { continue };
        if owner.block_name.is_some() || owner.is_std140 {
            continue;
        }
        out.push(slot);
    }
    out.into_boxed_slice()
}

/// Heap bytes retained by one optimized shader's opcode, initializer, constant and reflection
/// vectors.
pub(super) fn compiled_shader_bytes(shader: &CompiledShader) -> usize {
    shader.compiled_op_bytes()
        + shader.const_pool.capacity() * size_of::<u32>()
        + reflection_bytes(&shader.reflection)
}

/// Heap bytes retained by one linked program's bytecode and link tables, names included.
pub(super) fn compiled_program_bytes(program: &CompiledProgram) -> usize {
    let attributes = program.attributes.capacity() * size_of::<link::LinkedAttrib>()
        + program
            .attributes
            .iter()
            .map(|attrib| attrib.name.len())
            .sum::<usize>();
    let uniforms = program.uniforms.capacity() * size_of::<link::LinkedUniform>()
        + program
            .uniforms
            .iter()
            .map(|uniform| uniform.name.len() + uniform.block_name.as_ref().map_or(0, String::len))
            .sum::<usize>();
    let varyings = program.varyings.capacity() * size_of::<link::LinkedVarying>()
        + program
            .varyings
            .iter()
            .map(|varying| varying.name.len())
            .sum::<usize>();
    compiled_shader_bytes(&program.vs)
        + compiled_shader_bytes(&program.fs)
        + attributes
        + uniforms
        + varyings
}

/// Truncates an info log to `MAX_INFO_LOG_BYTES` without splitting a UTF-8 character.
pub(super) fn truncate_info_log(mut log: String) -> String {
    if log.len() <= MAX_INFO_LOG_BYTES {
        return log;
    }
    let mut end = MAX_INFO_LOG_BYTES;
    while !log.is_char_boundary(end) {
        end -= 1;
    }
    log.truncate(end);
    log
}

/// Applies one `old -> new` byte replacement to a retained-memory counter.
pub(super) fn replace_counter_bytes(counter: &mut usize, old: usize, new: usize) {
    *counter = counter.saturating_sub(old).saturating_add(new);
}

/// Heap bytes retained by one shader object: the object itself, packed source, log and boxed IR.
pub(super) fn shader_bytes(shader: &ShaderObject) -> usize {
    size_of::<ShaderObject>()
        + shader.source.heap_bytes()
        + shader.log.len()
        + shader.raw.as_deref().map_or(0, raw_shader_bytes)
}

/// Retained bytes of one buffer entry: the object itself plus its allocated capacity.
pub(super) fn buffer_bytes(buffer: &BufferObject) -> usize {
    size_of::<BufferObject>() + buffer.data.capacity()
}

/// Capacity one buffer upload keeps: reuse the allocation unless it is much larger than `new_len`.
pub(super) fn buffer_target_capacity(current_cap: usize, new_len: usize) -> usize {
    let shrink = new_len < current_cap / 2
        || current_cap > new_len.saturating_add(BUFFER_SHRINK_SLACK_BYTES);
    if current_cap >= new_len && !shrink {
        current_cap
    } else {
        new_len
    }
}

/// Retained bytes of one texture entry: the object itself plus every defined level.
pub(super) fn texture_bytes(texture: &Texture) -> usize {
    size_of::<Texture>() + texture.byte_size()
}

/// Retained bytes of one renderbuffer entry: the object itself plus its storage.
pub(super) fn renderbuffer_bytes(renderbuffer: &RenderbufferObject) -> usize {
    size_of::<RenderbufferObject>() + renderbuffer.data.len()
}

/// Retained bytes of one framebuffer entry: the object itself plus its shadow target.
pub(super) fn framebuffer_bytes(framebuffer: &FramebufferObject) -> usize {
    size_of::<FramebufferObject>() + framebuffer.target_byte_size()
}

/// Object plus its two boxed sampler-unit tables, charged when a program is created.
pub(super) fn program_object_bytes() -> usize {
    size_of::<ProgramObject>() + 2 * size_of::<[u32; MAX_SAMPLERS]>()
}

/// Heap bytes retained by one program object, including its linked bytecode and tables.
pub(super) fn program_bytes(program: &ProgramObject) -> usize {
    let uniforms = (program.vs_uniforms.len() + program.fs_uniforms.len()) * size_of::<f32>();
    let compiled = program.compiled.as_ref().map_or(0, |compiled| {
        size_of::<CompiledProgram>() + compiled_program_bytes(compiled)
    });
    let kernel = program
        .fast_kernel
        .as_ref()
        .map_or(0, |_| size_of::<NativeFragKernel>());
    let locations = program.locations.len() * size_of::<UniformLocationEntry>();
    let vs_uniform_mask = program.vs_uniform_mask.len() * size_of::<u64>();
    let blocks = (program.block_bindings.len() + program.block_data_sizes.len()) * size_of::<u32>();
    let attached = program.attached.len() * size_of::<u32>();
    let bound = program
        .bound_attribs
        .iter()
        .map(|(name, _)| name.len() + size_of::<u32>())
        .sum::<usize>();
    let tf = program
        .pending_tf_varyings
        .iter()
        .map(|name| name.len() + size_of::<String>())
        .sum::<usize>()
        + program.tf_layout.as_ref().map_or(0, |layout| {
            layout
                .varyings
                .iter()
                .map(|varying| varying.name.len() + size_of::<TfVaryingInfo>())
                .sum::<usize>()
        });
    let spec = program.fs_branch_slots.len() * size_of::<u32>()
        + program
            .fs_spec_source
            .as_ref()
            .map_or(0, |raw| raw_shader_bytes(raw))
        + program.fs_spec_cache.capacity() * size_of::<FsSpecVariant>()
        + program
            .fs_spec_cache
            .iter()
            .map(|variant| {
                variant.key.len() * size_of::<u32>()
                    + size_of::<CompiledProgram>()
                    + compiled_program_bytes(&variant.program)
                    + variant
                        .fast_kernel
                        .as_ref()
                        .map_or(0, |_| size_of::<NativeFragKernel>())
            })
            .sum::<usize>();
    program_object_bytes()
        + uniforms
        + compiled
        + kernel
        + locations
        + vs_uniform_mask
        + program.slab.heap_bytes()
        + blocks
        + program.vs_sampler_slots.len()
        + program.fs_sampler_slots.len()
        + (program.vs_sampler_targets.len() + program.fs_sampler_targets.len())
            * size_of::<TextureTarget>()
        + (program.vs_sampler_classes.len() + program.fs_sampler_classes.len())
            * size_of::<SamplerTypeClass>()
        + attached
        + bound
        + tf
        + spec
        + program
            .vs_fast
            .as_ref()
            .map_or(0, |kernel| kernel.heap_bytes())
        + program.log.len()
}

/// True for texture/sampler parameter names WebGL 2 adds to WebGL 1.
pub(super) fn is_webgl2_only_texture_pname(pname: u32) -> bool {
    matches!(
        pname,
        constants::TEXTURE_WRAP_R
            | constants::TEXTURE_BASE_LEVEL
            | constants::TEXTURE_MAX_LEVEL
            | constants::TEXTURE_MIN_LOD
            | constants::TEXTURE_MAX_LOD
            | constants::TEXTURE_COMPARE_MODE
            | constants::TEXTURE_COMPARE_FUNC
            | constants::TEXTURE_IMMUTABLE_FORMAT
            | constants::TEXTURE_IMMUTABLE_LEVELS
    )
}

/// Applies one `glTexParameteri`/`glSamplerParameteri` value; `Err` carries the GL error.
pub(super) fn apply_sampler_param(
    state: &mut SamplerState,
    pname: u32,
    param: i32,
) -> Result<(), u32> {
    let value = param as u32;
    let applied = match pname {
        constants::TEXTURE_MIN_FILTER => state.set_min_gl(value),
        constants::TEXTURE_MAG_FILTER => state.set_mag_gl(value),
        constants::TEXTURE_WRAP_S => state.set_wrap_s_gl(value),
        constants::TEXTURE_WRAP_T => state.set_wrap_t_gl(value),
        constants::TEXTURE_WRAP_R => state.set_wrap_r_gl(value),
        constants::TEXTURE_BASE_LEVEL => {
            if param < 0 {
                return Err(constants::INVALID_ENUM);
            }
            state.base_level = param as usize;
            true
        }
        constants::TEXTURE_MAX_LEVEL => {
            if param < 0 {
                return Err(constants::INVALID_ENUM);
            }
            state.max_level = param as usize;
            true
        }
        constants::TEXTURE_MIN_LOD => {
            state.min_lod = param as f32;
            true
        }
        constants::TEXTURE_MAX_LOD => {
            state.max_lod = param as f32;
            true
        }
        // `EXT_texture_filter_anisotropic` rejects a value below 1 with `INVALID_VALUE`.
        constants::TEXTURE_MAX_ANISOTROPY_EXT => return set_max_anisotropy(state, param as f32),
        constants::TEXTURE_COMPARE_MODE => {
            if !matches!(value, constants::NONE | constants::COMPARE_REF_TO_TEXTURE) {
                return Err(constants::INVALID_ENUM);
            }
            state.compare_mode = value;
            true
        }
        constants::TEXTURE_COMPARE_FUNC => {
            if crate::target::CompareFunc::from_gl(value).is_none() {
                return Err(constants::INVALID_ENUM);
            }
            state.compare_func = value;
            true
        }
        _ => false,
    };
    if applied {
        Ok(())
    } else {
        Err(constants::INVALID_ENUM)
    }
}

/// Stores a `TEXTURE_MAX_ANISOTROPY_EXT` level, clamped to the advertised capability.
pub(super) fn set_max_anisotropy(state: &mut SamplerState, value: f32) -> Result<(), u32> {
    if !value.is_finite() || value < 1.0 {
        return Err(constants::INVALID_VALUE);
    }
    state.max_anisotropy = value.min(MAX_ANISOTROPY);
    Ok(())
}

/// GL enum for a decoded magnification/minification filter.
pub(super) fn filter_gl(filter: FilterMode) -> u32 {
    match filter {
        FilterMode::Nearest => constants::NEAREST,
        FilterMode::Linear => constants::LINEAR,
    }
}

/// Combined `GL_TEXTURE_MIN_FILTER` enum for a sampler's filter and mip mode.
pub(super) fn min_filter_gl(state: &SamplerState) -> u32 {
    match (state.min_filter, state.mip_filter) {
        (FilterMode::Nearest, MipFilterMode::None) => constants::NEAREST,
        (FilterMode::Linear, MipFilterMode::None) => constants::LINEAR,
        (FilterMode::Nearest, MipFilterMode::Nearest) => constants::NEAREST_MIPMAP_NEAREST,
        (FilterMode::Linear, MipFilterMode::Nearest) => constants::LINEAR_MIPMAP_NEAREST,
        (FilterMode::Nearest, MipFilterMode::Linear) => constants::NEAREST_MIPMAP_LINEAR,
        (FilterMode::Linear, MipFilterMode::Linear) => constants::LINEAR_MIPMAP_LINEAR,
    }
}

/// GL enum for a decoded wrap mode.
pub(super) fn wrap_gl(wrap: WrapMode) -> u32 {
    match wrap {
        WrapMode::Repeat => constants::REPEAT,
        WrapMode::ClampToEdge => constants::CLAMP_TO_EDGE,
        WrapMode::MirroredRepeat => constants::MIRRORED_REPEAT,
    }
}

/// One cached dense dedup mapping: the unique vertex list and each position's unique slot.
#[derive(Clone, Debug)]
pub(super) struct DedupCacheEntry {
    /// Element-buffer slice identity the mapping was built from.
    pub(super) key: IndexSlice,
    pub(super) used_verts: Vec<u32>,
    pub(super) remapped: Vec<u32>,
    /// Token of the mapping, so a switch invalidates clip-key index shortcuts.
    pub(super) token: u64,
    /// LRU stamp, updated on every hit and insert.
    pub(super) last_use: u64,
}

impl DedupCacheEntry {
    /// Retained bytes at allocation capacity, so eviction frees what was reserved.
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.used_verts.capacity().saturating_mul(size_of::<u32>())
            + self.remapped.capacity().saturating_mul(size_of::<u32>())
    }
}

/// Bounded LRU cache of dense dedup mappings for alternating element buffers.
#[derive(Clone, Debug, Default)]
pub(super) struct DedupCache {
    pub(super) entries: Vec<DedupCacheEntry>,
    pub(super) bytes: usize,
    pub(super) clock: u64,
}

impl DedupCache {
    /// Position of the entry for `key`, or `None` on a miss.
    pub(super) fn find(&self, key: IndexSlice) -> Option<usize> {
        self.entries.iter().position(|entry| entry.key == key)
    }

    /// Marks entry `index` most recently used, advancing the LRU clock.
    pub(super) fn touch(&mut self, index: usize) {
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        if let Some(entry) = self.entries.get_mut(index) {
            entry.last_use = clock;
        }
    }

    /// Drops mappings whose source buffer is gone or was rewritten since they were built.
    pub(super) fn retain_fresh(&mut self, buffers: &IdMap<BufferObject>) {
        self.prune(|entry| {
            buffers
                .get(&entry.key.source.buffer)
                .is_some_and(|buffer| buffer.version == entry.key.source.version)
        });
    }

    /// Drops every cached mapping built from `buffer`, freeing its reservation.
    pub(super) fn drop_buffer(&mut self, buffer: u32) {
        self.prune(|entry| entry.key.source.buffer != buffer);
    }

    /// Retains entries the predicate keeps and subtracts evicted bytes from the total.
    fn prune(&mut self, mut keep: impl FnMut(&DedupCacheEntry) -> bool) {
        let mut removed = 0usize;
        self.entries.retain(|entry| {
            let kept = keep(entry);
            if !kept {
                removed = removed.saturating_add(entry.bytes());
            }
            kept
        });
        self.bytes = self.bytes.saturating_sub(removed);
    }

    /// Position of the least recently used entry.
    fn oldest_position(&self) -> Option<usize> {
        let mut oldest: Option<(usize, u64)> = None;
        for (position, entry) in self.entries.iter().enumerate() {
            if oldest.is_none_or(|(_, stamp)| entry.last_use < stamp) {
                oldest = Some((position, entry.last_use));
            }
        }
        oldest.map(|(position, _)| position)
    }

    /// Inserts `entry`, evicting stale and least recently used entries to hold both caps.
    #[inline(never)]
    pub(super) fn insert(&mut self, mut entry: DedupCacheEntry, buffers: &IdMap<BufferObject>) {
        self.retain_fresh(buffers);
        let bytes = entry.bytes();
        if bytes > DEDUP_CACHE_MAX_BYTES {
            return;
        }
        if let Some(position) = self.find(entry.key) {
            let replaced = self.entries.remove(position);
            self.bytes = self.bytes.saturating_sub(replaced.bytes());
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= DEDUP_CACHE_MAX_ENTRIES
                || self.bytes.saturating_add(bytes) > DEDUP_CACHE_MAX_BYTES)
        {
            let Some(position) = self.oldest_position() else {
                break;
            };
            let evicted = self.entries.remove(position);
            self.bytes = self.bytes.saturating_sub(evicted.bytes());
        }
        self.clock = self.clock.wrapping_add(1);
        entry.last_use = self.clock;
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push(entry);
    }
}

/// Which unique-vertex mapping a draw uses, so the expansion loop reads the slot directly.
#[derive(Clone, Copy)]
pub(super) enum Dedup {
    /// Dense span: the cached unique list and `dedup_remapped` slots are reusable.
    Dense,
    /// High span: `dedup_remapped[position]` is the unique slot.
    Sparse,
}

/// A logical readback rect and the backing rect of the capped default buffer covering it.
#[derive(Clone, Copy)]
pub(super) struct BackingRead {
    /// `[x, y, w, h]` in logical drawing-buffer pixels, as the caller asked for it.
    pub(super) logical: [i32; 4],
    /// `[x, y, w, h]` in backing pixels, rounded outward so no sample is lost.
    pub(super) backing: [i32; 4],
}

/// Entries a `StaticClipCache` keeps before it evicts the oldest.
pub(super) const CLIP_CACHE_MAX_ENTRIES: usize = 8;
/// Total bytes a `StaticClipCache` may retain across all entries.
pub(super) const CLIP_CACHE_MAX_BYTES: usize = 1_536 * 1024;
/// Largest raw entry (clip stream plus indices) a single cache entry stores.
pub(super) const CLIP_CACHE_MAX_ENTRY_BYTES: usize = 1024 * 1024;

/// Draw state that determines `reject_triangle_verts` output for one cached stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ClipRejectKey {
    pub(super) cull_mode: CullMode,
    pub(super) front_face: FrontFace,
    pub(super) height: u32,
    pub(super) viewport: [i32; 4],
}

impl ClipRejectKey {
    pub(super) fn new(state: &DrawState, height: u32) -> Self {
        let viewport = state.viewport;
        Self {
            cull_mode: state.cull_mode,
            front_face: state.front_face,
            height,
            viewport: [viewport.x, viewport.y, viewport.w, viewport.h],
        }
    }
}

/// Which buffer of a cached entry a hit draws from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CachedClipStream {
    Raw,
    Culled,
}

/// One cached vertex-shader result: compact clip vertices plus the indices that made them.
#[derive(Clone, Debug, Default)]
pub(super) struct ClipCacheEntry {
    pub(super) key: u128,
    pub(super) clip: Vec<f32>,
    pub(super) stride: usize,
    pub(super) indices: Vec<u32>,
    /// True when some triangle's vertices share an outside frustum half-space.
    pub(super) frustum_reject: bool,
    /// Draw state `culled` was built for, or `None` before the first rejected hit.
    pub(super) culled_key: Option<ClipRejectKey>,
    /// Culled copy of `clip` for `culled_key`; `None` when rejection left `clip` unchanged.
    pub(super) culled: Option<Vec<f32>>,
}

impl ClipCacheEntry {
    /// Retained bytes, priced at the allocations' capacity so eviction frees what was reserved.
    pub(super) fn bytes(&self) -> usize {
        self.clip.capacity().saturating_mul(size_of::<f32>())
            + self.indices.capacity().saturating_mul(size_of::<u32>())
            + self.culled.as_ref().map_or(0, |culled| {
                culled.capacity().saturating_mul(size_of::<f32>())
            })
    }
}

/// Bounded FIFO cache of static-draw vertex-shader output. A hit skips attribute fetch,
/// vertex shading, and clip-vertex construction for an unchanged draw.
#[derive(Clone, Debug, Default)]
pub(super) struct StaticClipCache {
    pub(super) entries: Vec<ClipCacheEntry>,
    pub(super) bytes: usize,
}

impl StaticClipCache {
    pub(super) fn position(&self, key: u128) -> Option<usize> {
        self.entries.iter().position(|entry| entry.key == key)
    }

    /// Inserts `entry`, evicting oldest entries until the entry and byte caps both hold.
    #[inline(never)]
    pub(super) fn insert(&mut self, entry: ClipCacheEntry) {
        let bytes = entry.bytes();
        if bytes > CLIP_CACHE_MAX_ENTRY_BYTES {
            return;
        }
        if let Some(position) = self.entries.iter().position(|old| old.key == entry.key) {
            let replaced = self.entries.remove(position);
            self.bytes = self.bytes.saturating_sub(replaced.bytes());
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= CLIP_CACHE_MAX_ENTRIES
                || self.bytes.saturating_add(bytes) > CLIP_CACHE_MAX_BYTES)
        {
            let evicted = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(evicted.bytes());
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push(entry);
    }

    /// Returns the stream to draw from for `entries[index]`, building and caching the
    /// culled copy for `state`/`height` when it was built for other state. The flag is
    /// true when a new culled stream was materialized.
    #[inline(never)]
    pub(super) fn prepare_culled(
        &mut self,
        index: usize,
        state: &DrawState,
        height: u32,
    ) -> (usize, CachedClipStream, bool) {
        let reject = ClipRejectKey::new(state, height);
        let entry = &mut self.entries[index];
        if entry.culled_key == Some(reject) {
            let stream = if entry.culled.is_some() {
                CachedClipStream::Culled
            } else {
                CachedClipStream::Raw
            };
            return (index, stream, false);
        }
        let old_bytes = entry.bytes();
        let mut culled = entry.culled.take().unwrap_or_default();
        culled.clear();
        culled.extend_from_slice(&entry.clip);
        reject_triangle_flat(&mut culled, entry.stride, state, height);
        let same = culled.len() == entry.clip.len();
        if same {
            drop(culled);
            entry.culled = None;
        } else {
            entry.culled = Some(culled);
        }
        entry.culled_key = Some(reject);
        let new_bytes = entry.bytes();
        let key = entry.key;
        self.bytes = self
            .bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        while self.bytes > CLIP_CACHE_MAX_BYTES && self.entries.len() > 1 {
            let Some(position) = self.entries.iter().position(|old| old.key != key) else {
                break;
            };
            let evicted = self.entries.remove(position);
            self.bytes = self.bytes.saturating_sub(evicted.bytes());
        }
        let index = self
            .entries
            .iter()
            .position(|old| old.key == key)
            .unwrap_or(0);
        let stream = if self.entries[index].culled.is_some() {
            CachedClipStream::Culled
        } else {
            CachedClipStream::Raw
        };
        (index, stream, true)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

/// FNV-1a 64-bit offset basis, the seed for the cache key's two independent hashes.
pub(super) const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
pub(super) const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Domain-separation tag for a sequential index range in `ClipKey`.
pub(super) const SEQ_INDICES_TAG: u64 = 0x5345_5155_454e_5449;

/// Finalizes a 64-bit value with the splitmix64 avalanche, keeping the second hash distinct.
pub(super) fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// Two-hash accumulator producing the 128-bit `StaticClipCache` key.
#[derive(Clone, Copy)]
pub(super) struct ClipKey {
    pub(super) lo: u64,
    pub(super) hi: u64,
}

impl ClipKey {
    pub(super) fn new() -> Self {
        Self {
            lo: FNV_OFFSET_BASIS,
            hi: FNV_OFFSET_BASIS ^ 0x9e37_79b9_7f4a_7c15,
        }
    }

    pub(super) fn write_u64(&mut self, value: u64) {
        self.lo = (self.lo ^ value).wrapping_mul(FNV_PRIME);
        self.hi = splitmix64(self.hi ^ value);
    }

    pub(super) fn write_u32(&mut self, value: u32) {
        self.write_u64(value as u64);
    }

    pub(super) fn write_f32(&mut self, value: f32) {
        // Bits, not value: `-0.0` and distinct NaNs must not alias a different uniform.
        self.write_u64(value.to_bits() as u64);
    }

    pub(super) fn write_f32s(&mut self, values: &[f32]) {
        let mut chunks = values.chunks_exact(2);
        for pair in &mut chunks {
            let lo = pair[0].to_bits() as u64;
            let hi = pair[1].to_bits() as u64;
            self.write_u64(lo | (hi << 32));
        }
        if let Some(&last) = chunks.remainder().first() {
            self.write_f32(last);
        }
    }

    pub(super) fn write_u32s(&mut self, values: &[u32]) {
        let mut chunks = values.chunks_exact(2);
        for pair in &mut chunks {
            self.write_u64(pair[0] as u64 | ((pair[1] as u64) << 32));
        }
        if let Some(&last) = chunks.remainder().first() {
            self.write_u32(last);
        }
    }

    pub(super) fn finish(self) -> u128 {
        ((self.lo as u128) << 64) | self.hi as u128
    }
}

#[cfg(test)]
mod tests {
    use super::IdMap;

    #[test]
    fn flat_ids_round_trip_and_sparse_ids_overflow() {
        let mut map: IdMap<u32> = IdMap::default();
        for id in 1..=64 {
            assert_eq!(map.insert(id, id * 10), None);
        }
        assert_eq!(map.len(), 64);
        for id in 1..=64 {
            *map.get_mut(&id).unwrap() += 1;
            assert_eq!(map.get(&id), Some(&(id * 10 + 1)));
            assert!(map.contains_key(&id));
        }
        assert!(map.iter_mut().all(|(id, value)| *value == id * 10 + 1));
        assert_eq!(map.insert(5, 999), Some(51));
        assert_eq!(map.len(), 64);
        assert_eq!(map.iter().count(), 64);
        assert_eq!(map.values().copied().sum::<u32>(), 21_812);
        assert_eq!(map.get(&65), None);
        assert_eq!(map.remove(&65), None);
        assert_eq!(map.insert(u32::MAX, 7), None);
        assert_eq!(map.insert(0, 3), None);
        assert_eq!((map.get(&u32::MAX), map.get(&0)), (Some(&7), Some(&3)));
        assert_eq!(map.len(), 66);
        assert!(map.slots.len() <= 64, "sparse ids must not grow the slab");
        assert_eq!(map.iter().count(), 66);
        assert_eq!((map.remove(&u32::MAX), map.remove(&0)), (Some(7), Some(3)));
        assert_eq!(map.len(), 64);
        assert_eq!(map.remove(&5), Some(999));
        assert_eq!(map.remove(&5), None);
        assert_eq!(map.len(), 63);
        map.clear();
        assert!(map.is_empty());
        assert_eq!(map.iter().count(), 0);
        assert_eq!(map.get(&1), None);
    }
}
