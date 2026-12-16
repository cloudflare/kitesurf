// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebGL 1 & WebGL 2 state machine, object registries, and memory budget enforcement.

pub mod constants;

mod program_slab;
mod source_pack;

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::mem::size_of;

use program_slab::StringSlab;
use source_pack::PackedSource;

use crate::draw_state::{
    ClipVertex, ClipVerts, CullMode, DrawState, FrontFace, PrimitiveMode, CLIP_HEADER_FLOATS,
};
use crate::math::{Lane16, Lane4};
use crate::raster::{NativeFragKernel, Rasterizer};
use crate::shader::glsl;
use crate::shader::ir::{
    vert_out, AttribDesc, CompiledShader, GlApi, GlType, Op, RawShader, ShaderReflection,
    ShaderStage, UniformDesc, VaryingDesc, MAX_ATTRIB_SLOTS, MAX_MRT_OUTPUTS, MAX_SAMPLERS,
    MAX_VARYING_SLOTS,
};
use crate::shader::link::{self, LinkedProgram};
use crate::shader::opt;
use crate::shader::vm::{ShaderVm, VertexBuiltins};
use crate::shader::vs_fast::{VsFastKernel, VsFastPlan, VsFastScratch};
use crate::shader::CompiledProgram;
use crate::target::{
    BlendState, ColorFormat, ColorPlane, DepthState, Rect, RenderTarget, StencilState,
    MAX_TARGET_DIM,
};
use crate::texture::{
    BoundSamplers, FilterMode, MipFilterMode, SamplerState, TexDataType, TexFormat, Texture,
    TextureTarget, UnpackParams, WrapMode, MAX_TEXTURE_DIM,
};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4, f32x4_ge, f32x4_lt, f32x4_splat, i32x4_add, i32x4_eq, i32x4_lt, i32x4_ne, i32x4_shl,
    i32x4_splat, i64x2, i64x2_extract_lane, i8x16_bitmask, u16x8_narrow_i32x4,
    u32x4_extend_low_u16x8, u32x4_shr, v128_and, v128_bitselect, v128_or,
};

/// Hasher for internal object-id registries, whose keys are context-allocated ids.
#[derive(Clone, Copy, Default)]
struct IdHasher(u64);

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

#[derive(Clone, Copy, Default)]
struct IdBuildHasher;

impl BuildHasher for IdBuildHasher {
    type Hasher = IdHasher;

    fn build_hasher(&self) -> IdHasher {
        IdHasher(0)
    }
}

/// Object-id registry, avoiding SipHash on sequential internal ids in hot draw lookups.
type IdMap<V> = HashMap<u32, V, IdBuildHasher>;

/// Hard cap on retained GPU-side memory for one context (Workers isolate safety).
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 32 * 1024 * 1024;

/// Maximum shader source length in bytes; longer sources are rejected.
pub const MAX_SHADER_SOURCE_BYTES: usize = 1024 * 1024;

/// Maximum retained shader/program info log; longer messages are truncated on a char boundary.
const MAX_INFO_LOG_BYTES: usize = 8 * 1024;

/// Shader info log kept when a compile is refused for memory, if it fits the budget.
const SHADER_OOM_LOG: &str = "shader exceeds max_memory_bytes";

/// Program info log kept when a link is refused for memory, if it fits the budget.
const PROGRAM_OOM_LOG: &str = "program exceeds max_memory_bytes";

/// Maximum live GL objects (buffers, textures, shaders, programs, framebuffers, etc.).
pub const MAX_LIVE_OBJECTS: usize = 65_536;

/// Maximum mip levels for one texture (`floor(log2(4096)) + 1`).
const MAX_TEXTURE_MIP_LEVELS: usize = 32;

/// Bytes charged for one texture's zero-level mask side entry.
const TEXTURE_ZERO_ENTRY_BYTES: usize = size_of::<(u32, u32)>();

/// Maximum vertex attribute locations (`MAX_VERTEX_ATTRIBS`).
pub const MAX_VERTEX_ATTRIBS: usize = 16;

/// Maximum identifier length `bindAttribLocation` accepts, per the WebGL name limit.
const MAX_PROGRAM_IDENTIFIER_BYTES: usize = 256;

/// Transient budget per vertex buffer in one instanced raster pass: 5 MiB of clip vertices.
const MAX_INSTANCED_BATCH_BYTES: usize = 5 * 1024 * 1024;

/// Compact clip bytes one streamed chunk may hold: the 4.5 MiB the fixed 16,384 x 276 B
/// `ClipVertex` transient used, rounded down, so chunking never raises peak memory.
const MAX_DRAW_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Retained scratch above this many bytes is released instead of pinned between draws.
const MAX_RETAINED_SCRATCH_BYTES: usize = 8 * 1024 * 1024;

/// Unbound FBO targets above this total byte count are evicted to their attachments.
const MAX_INACTIVE_FBO_TARGET_BYTES: usize = 8 * 1024 * 1024;

/// Indices of the last dense dedup input whose remap stays cached in the draw scratch.
const MAX_DEDUP_CACHE_INDICES: usize = 65_536;

/// Slack above an upload size before a buffer's old capacity is released.
const BUFFER_SHRINK_SLACK_BYTES: usize = 64 * 1024;

/// Vertex cap for one streamed chunk or instanced batch, whatever its compact stride.
const MAX_DRAW_CHUNK_VERTS: usize = 131_072;

/// Total vertices one draw call may stream, so a single call cannot run unbounded.
const MAX_TOTAL_DRAW_VERTS: usize = 4_000_000;

/// Maximum uniform buffer binding points (`MAX_UNIFORM_BUFFER_BINDINGS`).
pub const MAX_UBO_BINDINGS: usize = 16;

/// `MAX_SAMPLES`, the largest sample count `renderbufferStorageMultisample` accepts.
const MAX_SAMPLES: u32 = 4;

/// `MAX_ARRAY_TEXTURE_LAYERS`, the layer cap a 2D array `texImage3D` accepts.
const MAX_ARRAY_TEXTURE_LAYERS: u32 = 256;

/// `MAX_UNIFORM_BLOCK_SIZE` reported to shaders and `getParameter`.
const MAX_UNIFORM_BLOCK_SIZE: i32 = 16_384;

/// `UNIFORM_BUFFER_OFFSET_ALIGNMENT` reported by `getParameter`.
const UNIFORM_BUFFER_OFFSET_ALIGNMENT: i32 = 256;

/// `MAX_TEXTURE_LOD_BIAS` reported by `getParameter`.
const MAX_TEXTURE_LOD_BIAS: f32 = 2.0;

/// `MAX_TEXTURE_MAX_ANISOTROPY_EXT` reported by `getParameter`: the sampler is isotropic,
/// and the extension requires a capability of at least `1.0`.
const MAX_ANISOTROPY: f32 = 1.0;

/// `MAX_ELEMENTS_VERTICES`/`MAX_ELEMENTS_INDICES` reported by `getParameter`.
const MAX_ELEMENTS: i32 = 65_536;

/// `gl_MaxVertexUniformVectors`, matching the ES 3.00 limit the frontend declares.
const MAX_VERTEX_UNIFORM_VECTORS: usize = 256;

/// `gl_MaxFragmentUniformVectors`, matching the ES 3.00 limit the frontend declares.
const MAX_FRAGMENT_UNIFORM_VECTORS: usize = 224;

/// Extensions implemented for WebGL 1, reported verbatim by `get_supported_extensions`.
const WEBGL1_EXTENSIONS: &[&str] = &[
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
];

/// Extensions implemented for WebGL 2; the WebGL 1 list above is core functionality there.
const WEBGL2_EXTENSIONS: &[&str] = &[
    "EXT_color_buffer_float",
    "EXT_color_buffer_half_float",
    "OES_texture_float_linear",
    "WEBGL_lose_context",
];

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
    /// Pack large (>= 512x512) opaque diffuse (non-normal-map) textures as RGB565 (2 B/px).
    pub rgb565_diffuse: bool,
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
            rgb565_diffuse: false,
            pressure_downscale_bytes: 0,
            clamp_to_display_box: false,
        }
    }

    /// Kitesurf's browser defaults: the knobs the lossy study found visually clean.
    pub const fn balanced() -> Self {
        Self {
            bilinear_mipmaps: true,
            vrs_2x2: true,
            rgb565_diffuse: true,
            pressure_downscale_bytes: 48 * 1024 * 1024,
            clamp_to_display_box: true,
        }
    }
}

/// A `getParameter` result, mirroring the WebGL return types per parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum ParameterValue {
    Int(i32),
    Ints(Vec<i32>),
    Float(f32),
    Floats(Vec<f32>),
    Bool(bool),
    BoolArray(Vec<bool>),
    String(String),
    /// A parameter this renderer does not expose.
    Unsupported,
}

#[derive(Clone, Debug, Default)]
struct BufferObject {
    data: Vec<u8>,
    /// Monotonic write generation, so a cache can tell an unchanged VBO from a rewritten one.
    version: u64,
}

/// Identity of a decoded element-buffer range, so a repeated `drawElements` skips decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IndexSource {
    buffer: u32,
    version: u64,
    ty: u32,
    offset: usize,
    count: usize,
}

/// One slice of a decoded index list, so a repeated draw skips comparing the index bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IndexSlice {
    source: IndexSource,
    start: usize,
    end: usize,
}

/// Cache key of one program's expanded attribute layout on one VAO layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttributeLayoutKey {
    program: u32,
    link_gen: u64,
    vao: u32,
    vao_layout_gen: u64,
}

#[derive(Clone, Copy, Debug)]
struct VertexAttrib {
    enabled: bool,
    size: i32,
    ty: u32,
    normalized: bool,
    stride: i32,
    offset: usize,
    divisor: u32,
    buffer: u32,
    /// Set by `vertexAttribIPointer`, reported by `VERTEX_ATTRIB_ARRAY_INTEGER`.
    integer: bool,
    generic: [f32; 4],
}

impl VertexAttrib {
    const DEFAULT: Self = Self {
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
enum AttribPointer {
    Float,
    Integer,
}

#[derive(Clone, Debug)]
struct VertexArray {
    attribs: [VertexAttrib; MAX_VERTEX_ATTRIBS],
    element_buffer: u32,
    /// Bumped by any attribute layout, enable or generic value change, so a cached draw
    /// key invalidates when the VAO's inputs change.
    layout_gen: u64,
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
static EMPTY_VAO: VertexArray = VertexArray {
    attribs: [VertexAttrib::DEFAULT; MAX_VERTEX_ATTRIBS],
    element_buffer: 0,
    layout_gen: 0,
};

/// One active attribute resolved once per draw call, hoisting the buffer lookup and layout.
#[derive(Clone, Copy)]
struct ResolvedAttrib {
    slot: usize,
    enabled: bool,
    generic: [f32; 4],
    /// Index into the draw's `[&[u8]; MAX_VERTEX_ATTRIBS]` buffer-slice table.
    data_index: u8,
    size: usize,
    comp_size: usize,
    stride: usize,
    offset: usize,
    ty: u32,
    normalized: bool,
    divisor: u32,
    is_float: bool,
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
        }
    }
}



#[derive(Clone, Debug)]
struct ShaderObject {
    stage: u32,
    /// Packed source, so a retained shader keeps a fraction of the GLSL it was given.
    source: PackedSource,
    compiled: bool,
    log: String,
    /// Frontend IR, consumed by the first link so no program keeps a second copy.
    raw: Option<Box<RawShader>>,
    /// Set by `delete_shader`; the object is reaped once `attach_count` reaches zero.
    deleted: bool,
    /// Programs this shader is attached to, counting one per attaching program.
    attach_count: u32,
}

impl ShaderObject {
    /// Rebuilds the frontend IR from the packed source when a later link needs it again.
    fn reparse(&self, api: GlApi) -> Option<RawShader> {
        let stage = GlContext::stage_of(self.stage)?;
        glsl::compile_stage(&self.source.unpack(), stage, api).ok()
    }
}

// Workers ship wasm32, where a retained shader must stay inside two 8-byte slots.
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ShaderObject>() <= 48);

/// One resolvable uniform location, including one array element.
#[derive(Clone, Debug)]
struct UniformLocationEntry {
    vs_offset: Option<u16>,
    fs_offset: Option<u16>,
    remaining: usize,
    is_sampler: bool,
    is_bool: bool,
    /// Declared type, so `getUniform` returns the value in the WebGL shape for that type.
    ty: GlType,
    /// Sampler slot in the vertex stage, independent of the fragment stage's own slots.
    vs_sampler_slot: Option<u8>,
    /// Sampler slot in the fragment stage, independent of the vertex stage's own slots.
    fs_sampler_slot: Option<u8>,
}

/// Booleans are lane masks in the VM, so any nonzero scalar becomes all-ones bits.
/// `NaN != 0.0` keeps an already-masked `f32::from_bits(u32::MAX)` value intact.
fn bool_lane(value: f32) -> f32 {
    if value != 0.0 {
        f32::from_bits(u32::MAX)
    } else {
        0.0
    }
}

fn is_bool_type(ty: GlType) -> bool {
    matches!(ty, GlType::Bool | GlType::BVec2 | GlType::BVec3 | GlType::BVec4)
}

/// True for the integer uniform types, which `getUniform` reports as `Int`/`Ints`.
fn is_integer_type(ty: GlType) -> bool {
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
fn sampler_texture_target(ty: GlType) -> TextureTarget {
    match ty {
        GlType::SamplerCube | GlType::SamplerCubeShadow | GlType::ISamplerCube
        | GlType::USamplerCube => TextureTarget::CubeMap,
        GlType::Sampler2DArray | GlType::Sampler2DArrayShadow | GlType::ISampler2DArray
        | GlType::USampler2DArray => TextureTarget::Tex2DArray,
        GlType::Sampler3D | GlType::ISampler3D | GlType::USampler3D => TextureTarget::Tex3D,
        _ => TextureTarget::Tex2D,
    }
}

/// True when no draw-level op writes a register that `ShaderVm::init_draw` fills, so its
/// constants, uniforms and setup results survive every draw until the next `init_draw`.
#[inline(never)]
fn setup_state_stable(shader: &CompiledShader) -> bool {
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

/// One uniform-block field copy from a bound buffer into a stage uniform buffer.
#[derive(Clone, Copy, Debug)]
struct UniformBlockCopy {
    is_vs: bool,
    dst: usize,
    buffer_id: u32,
    byte: usize,
    count: usize,
    is_bool: bool,
}

/// Most draw-time constant-uniform specializations one program keeps before falling back to
/// its unspecialized fragment stage, so a varying uniform never recompiles per draw.
const MAX_FS_SPEC_VARIANTS: usize = 4;

/// One fragment stage specialized for the constant values of `ProgramObject::fs_branch_slots`.
#[derive(Clone, Debug)]
struct FsSpecVariant {
    /// `f32::to_bits()` of each branch slot, in `fs_branch_slots` order.
    key: Box<[u32]>,
    /// The program with this variant's fragment stage, sharing every other linked table.
    program: Box<CompiledProgram>,
    /// Kernel recognized for the specialized stage before compaction, as `link_program` does.
    fast_kernel: Option<Box<NativeFragKernel>>,
}

/// One folded vertex-stage plan, keyed by the draw it was folded for.
#[derive(Clone, Debug)]
struct VsPlanCache {
    /// `(program, uniform_gen, instance-attribute mask)` the plan was prepared from.
    key: (u32, u64, u64),
    plan: VsFastPlan,
}

/// Rebuilds the folded vertex plan when the draw key changes, recycling the dropped step buffer.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn update_vs_plan(
    vs_plan: &mut Option<VsPlanCache>,
    vs_scratch: &mut VsFastScratch,
    kernel: &VsFastKernel,
    uniforms: &[f32],
    pid: u32,
    uniform_gen: u64,
    inst_attr_mask: u64,
) {
    let plan_key = (pid, uniform_gen, inst_attr_mask);
    if vs_plan.as_ref().map(|cache| cache.key) == Some(plan_key) {
        return;
    }
    let previous = vs_plan.take().map(|cache| cache.plan);
    vs_scratch.recycle(previous);
    *vs_plan = kernel
        .prepare_with_scratch(vs_scratch, uniforms, inst_attr_mask)
        .map(|plan| VsPlanCache { key: plan_key, plan });
}

#[derive(Clone, Debug)]
struct ProgramObject {
    attached: Vec<u32>,
    bound_attribs: Vec<(String, u32)>,
    linked: bool,
    log: String,
    compiled: Option<Box<CompiledProgram>>,
    /// Fragment kernel recognized once at link time, so a draw skips re-recognition.
    fast_kernel: Option<Box<NativeFragKernel>>,
    /// Vertex kernel recognized once at link time, so a draw skips re-recognition.
    vs_fast: Option<VsFastKernel>,
    locations: Box<[UniformLocationEntry]>,
    /// Uniform location and uniform block names, packed and sorted for binary search.
    slab: StringSlab,
    vs_uniforms: Box<[f32]>,
    fs_uniforms: Box<[f32]>,
    /// Vertex-stage sampler unit per slot; a slot index is that stage's own linked slot.
    vs_sampler_units: Box<[u32; MAX_SAMPLERS]>,
    /// Fragment-stage sampler unit per slot, kept apart so equal slot indices never collide.
    fs_sampler_units: Box<[u32; MAX_SAMPLERS]>,
    /// Vertex-stage sampler slots this program reads, so a draw skips the unused ones.
    vs_sampler_slots: Box<[u8]>,
    /// Fragment-stage sampler slots this program reads, so a draw skips the unused ones.
    fs_sampler_slots: Box<[u8]>,
    /// Texture target of each `vs_sampler_slots` entry, so a draw reads the matching binding.
    vs_sampler_targets: Box<[TextureTarget]>,
    /// Texture target of each `fs_sampler_slots` entry, so a draw reads the matching binding.
    fs_sampler_targets: Box<[TextureTarget]>,
    block_bindings: Box<[u32]>,
    /// UBO generation this program's stage uniforms were last copied from.
    ubo_sync_generation: u64,
    /// Bumped whenever a stage uniform value changes or the program re-links, so a draw can
    /// reuse the previous `ShaderVm::init_draw` when both program and generation match.
    uniform_gen: u64,
    /// `uniform_gen` at the last draw, so a clip-cache key is skipped while uniforms animate.
    clip_cache_gen: u64,
    /// Draw identity and buffer versions of the last clip-cache probe.
    clip_probe_valid: bool,
    clip_probe_id: u64,
    clip_probe_sig: u64,
    /// True when the same draw's buffer versions changed on consecutive draws.
    clip_probe_changed: bool,
    /// Global buffer-write generation when `clip_probe_sig` was computed.
    clip_probe_buf_gen: u64,
    /// Cached 128-bit clip key and the inputs it was built from.
    clip_key_valid: bool,
    clip_key: u128,
    clip_key_probe_id: u64,
    clip_key_probe_sig: u64,
    clip_key_uniform_gen: u64,
    clip_key_link_gen: u64,
    clip_key_indices_gen: u64,
    /// True when no draw-level op writes a register `ShaderVm::init_draw` fills, so the
    /// register file still holds this shader's constants, uniforms and setup results.
    vs_setup_stable: bool,
    /// Fragment uniform slots whose value gates a branch, ascending; empty for a shader with
    /// no such gate, so a draw pays nothing for specialization.
    fs_branch_slots: Box<[u32]>,
    /// Post-link fragment IR, kept only when `fs_branch_slots` is non-empty.
    fs_spec_source: Option<Box<RawShader>>,
    /// Specializations keyed by `fs_branch_slots` values, capped at `MAX_FS_SPEC_VARIANTS`.
    fs_spec_cache: Vec<FsSpecVariant>,
    /// Set by `delete_program`; a deleted program stays usable while it is current.
    deleted: bool,
}

impl ProgramObject {
    fn new() -> Self {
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
            vs_sampler_units: Box::new([0; MAX_SAMPLERS]),
            fs_sampler_units: Box::new([0; MAX_SAMPLERS]),
            vs_sampler_slots: Box::new([]),
            fs_sampler_slots: Box::new([]),
            vs_sampler_targets: Box::new([]),
            fs_sampler_targets: Box::new([]),
            block_bindings: Box::new([]),
            ubo_sync_generation: 0,
            uniform_gen: 0,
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
        }
    }
}

// A program lives behind a `Box`, so a registry bucket holds one pointer, not the whole object.
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<Box<ProgramObject>>() <= 4);

/// Linked and optimized stages handed from `build_linked_stages` to the commit helper, boxed so
/// the value never lives on `link_program`'s stack frame.
struct LinkedStages {
    compiled: Box<CompiledProgram>,
    fast_kernel: Option<Box<NativeFragKernel>>,
    vs_fast: Option<VsFastKernel>,
    fs_branch_slots: Box<[u32]>,
    fs_spec_source: Option<Box<RawShader>>,
    vs_setup_stable: bool,
}

/// Consumes each attached shader's raw IR, re-parsing when a later link needs it again.
#[inline(never)]
fn take_stage_raws(
    shaders: &mut IdMap<ShaderObject>,
    attached: &[u32],
    api: GlApi,
    memory_bytes: usize,
    max_memory_bytes: usize,
) -> (Option<Box<RawShader>>, Option<Box<RawShader>>, bool) {
    let mut vs = None;
    let mut fs = None;
    let mut over_budget = false;
    for &sid in attached {
        let Some(shader) = shaders.get_mut(&sid) else { continue };
        if !shader.compiled {
            continue;
        }
        // A second link re-parses the packed source instead of retaining the IR twice.
        let raw = match shader.raw.take() {
            Some(raw) => Some(raw),
            None => match shader.reparse(api) {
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
fn boxed_fast_kernel(program: &CompiledProgram) -> Option<Box<NativeFragKernel>> {
    crate::raster::recognize_fast_kernel(program, true, true).map(Box::new)
}

/// Detects the folded vertex kernel in its own frame, keeping its SIMD register use off links.
#[inline(never)]
fn detect_vs_fast(vs: &CompiledShader) -> Option<VsFastKernel> {
    VsFastKernel::detect(vs)
}

/// Links two stages and returns the result boxed so the caller keeps no large local.
#[inline(never)]
fn link_stages_boxed(
    vs: Box<RawShader>,
    fs: Box<RawShader>,
    bound: &[(String, u32)],
) -> Result<Box<LinkedProgram>, String> {
    link::link_raw(*vs, *fs, bound).map(Box::new)
}

/// Clones a stage IR onto the heap for draw-time specialization.
#[inline(never)]
fn boxed_raw_clone(raw: &RawShader) -> Box<RawShader> {
    Box::new(raw.clone())
}

/// Optimizes both linked stages into a boxed `CompiledProgram`.
#[inline(never)]
fn build_compiled_program(linked: Box<LinkedProgram>) -> Result<Box<CompiledProgram>, String> {
    let LinkedProgram {
        vs,
        fs,
        attributes,
        uniforms,
        varyings,
        total_varying_slots,
        vs_uniform_f32s,
        fs_uniform_f32s,
        flat_varying_mask,
    } = *linked;
    Ok(Box::new(CompiledProgram {
        vs: opt::optimize_and_verify(vs)?,
        fs: opt::optimize_and_verify(fs)?,
        attributes,
        uniforms,
        varyings,
        total_varying_slots,
        vs_uniform_f32s,
        fs_uniform_f32s,
        flat_varying_mask,
    }))
}

/// Links, optimizes and recognizes kernels for both stages in one outlined frame.
#[inline(never)]
fn build_linked_stages(
    vs: Box<RawShader>,
    fs: Box<RawShader>,
    bound: &[(String, u32)],
) -> Result<Box<LinkedStages>, String> {
    let linked = link_stages_boxed(vs, fs, bound)?;
    // The post-varying-remap fragment IR is the one specialization must start from, and the
    // optimizer consumes it, so keep a copy only when a gate makes one worth keeping.
    let fs_branch_slots = fs_spec_slots(&linked.fs, &linked.uniforms, linked.fs_uniform_f32s);
    let fs_spec_source =
        if fs_branch_slots.is_empty() { None } else { Some(boxed_raw_clone(&linked.fs)) };
    let mut compiled = build_compiled_program(linked)?;
    let vs_setup_stable = setup_state_stable(&compiled.vs);
    // Recognize before compaction empties the wide op stream this walks; discard tapes cache.
    let fast_kernel = boxed_fast_kernel(&compiled);
    let vs_fast = detect_vs_fast(&compiled.vs);
    // The link tables and slab now own every name the stage reflection duplicated.
    compiled.vs.compact_for_program();
    compiled.fs.compact_for_program();
    Ok(Box::new(LinkedStages {
        compiled,
        fast_kernel,
        vs_fast,
        fs_branch_slots,
        fs_spec_source,
        vs_setup_stable,
    }))
}

/// Resolves each stage's sampler slot targets from the linked uniform table.
#[inline(never)]
fn build_stage_targets(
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
fn previous_program_state(
    programs: &IdMap<Box<ProgramObject>>,
    prog: u32,
) -> (usize, u64, bool) {
    let previous = programs.get(&prog).expect("program");
    (program_bytes(previous), previous.uniform_gen, previous.deleted)
}

/// Replaces one program object and returns its committed byte size.
#[inline(never)]
fn commit_program(
    programs: &mut IdMap<Box<ProgramObject>>,
    prog: u32,
    candidate: Box<ProgramObject>,
) -> usize {
    if let Some(program) = programs.get_mut(&prog) {
        *program = candidate;
    }
    programs.get(&prog).map_or(0, |program| program_bytes(program))
}

/// Builds, prices and commits a linked `ProgramObject` without holding it on `link_program`.
#[inline(never)]
fn build_and_commit_program(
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
        fs_branch_slots,
        fs_spec_source,
        vs_setup_stable,
    } = *stages;
    let vs_uniform_f32s = compiled.vs_uniform_f32s;
    let fs_uniform_f32s = compiled.fs_uniform_f32s;
    let (locations, slab) = build_locations(&compiled);
    // Each stage keeps its own slot table: a vertex-stage `sampler2DArray` on slot 0 and a
    // fragment-stage `sampler2D` on slot 0 are different units, not one shared slot.
    let (vs_targets, fs_targets) = build_stage_targets(&compiled);
    let (vs_sampler_slots, vs_sampler_targets) =
        collect_stage_slots(&locations, &vs_targets, |entry| entry.vs_sampler_slot);
    let (fs_sampler_slots, fs_sampler_targets) =
        collect_stage_slots(&locations, &fs_targets, |entry| entry.fs_sampler_slot);
    let block_count = slab.block_count();
    let (old_total, previous_gen, deleted) = previous_program_state(programs, prog);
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
        vs_sampler_units: Box::new([0; MAX_SAMPLERS]),
        fs_sampler_units: Box::new([0; MAX_SAMPLERS]),
        vs_sampler_slots: vs_sampler_slots.into_boxed_slice(),
        fs_sampler_slots: fs_sampler_slots.into_boxed_slice(),
        vs_sampler_targets: vs_sampler_targets.into_boxed_slice(),
        fs_sampler_targets: fs_sampler_targets.into_boxed_slice(),
        block_bindings: vec![u32::MAX; block_count].into_boxed_slice(),
        ubo_sync_generation: 0,
        uniform_gen,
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
    });
    let mut new_total = program_bytes(&candidate);
    if memory_bytes.saturating_sub(old_total).saturating_add(new_total) > max_memory_bytes {
        // The specialization IR is optional: drop it before refusing a link that fit before.
        candidate.fs_branch_slots = Box::new([]);
        candidate.fs_spec_source = None;
        new_total = program_bytes(&candidate);
    }
    if memory_bytes.saturating_sub(old_total).saturating_add(new_total) > max_memory_bytes {
        return Err(PROGRAM_OOM_LOG.to_string());
    }
    let actual = commit_program(programs, prog, candidate);
    Ok((old_total, actual))
}

#[derive(Clone, Debug)]
struct RenderbufferObject {
    width: u32,
    height: u32,
    data: Vec<u8>,
    is_float: bool,
    is_depth: bool,
    is_stencil: bool,
    /// True while every byte of `data` is still zero from storage allocation.
    zeroed: bool,
    /// `glRenderbufferStorageMultisample` sample count; `0` for a single-sample store.
    samples: u32,
    /// Internal format the store was specified with, reported by `getRenderbufferParameter`.
    internal_fmt: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attachment {
    /// `layer` is `0` for a 2D/cube attachment and the image index for an array/3D one.
    Texture { id: u32, level: i32, face: usize, layer: usize },
    Renderbuffer { id: u32 },
}

/// `READ_BUFFER` selection. `Default` is distinct from `None`, because `readBuffer(NONE)`
/// disables every read path while an unset selection reads the first color attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadBuffer {
    /// `readBuffer` was never called; the first color attachment is read.
    Default,
    /// `readBuffer(NONE)`: every read raises `INVALID_OPERATION`.
    None,
    /// `readBuffer(COLOR_ATTACHMENTi)`.
    Attachment(usize),
}

/// Dirty bit for one color plane; color plane `index` uses bit `index`.
const FBO_DEPTH_DIRTY_BIT: u8 = 1 << MAX_MRT_OUTPUTS;
const FBO_STENCIL_DIRTY_BIT: u8 = 1 << (MAX_MRT_OUTPUTS + 1);

/// `cap_bits` flags for the caps the draw-state refresh reads.
const CAP_DEPTH_TEST: u16 = 1 << 0;
const CAP_STENCIL_TEST: u16 = 1 << 1;
const CAP_BLEND: u16 = 1 << 2;
const CAP_CULL_FACE: u16 = 1 << 3;
const CAP_SCISSOR_TEST: u16 = 1 << 4;
const CAP_POLYGON_OFFSET_FILL: u16 = 1 << 5;

#[derive(Clone, Debug)]
struct FramebufferObject {
    colors: [Option<Attachment>; MAX_MRT_OUTPUTS],
    depth: Option<Attachment>,
    stencil: Option<Attachment>,
    target: RenderTarget,
    draw_buffers: [Option<usize>; MAX_MRT_OUTPUTS],
    read_buffer: ReadBuffer,
    /// True once the caller set `drawBuffers`, so a refresh keeps the mapping.
    draw_buffers_explicit: bool,
    /// Color planes (bits 0..4), depth, and stencil written since their last upload.
    fbo_dirty_mask: u8,
    /// True while `id` sits in `GlContext::dirty_fbos` for a dirty texture attachment.
    dirty_listed: bool,
    /// True when `target` was dropped to free memory and must be rebuilt from its attachments.
    target_evicted: bool,
    /// True when a shared texture or renderbuffer was written by another FBO since hydration.
    attachments_stale: bool,
}

impl FramebufferObject {
    fn new() -> Self {
        Self {
            colors: core::array::from_fn(|_| None),
            depth: None,
            stencil: None,
            target: empty_target(),
            draw_buffers: core::array::from_fn(|_| None),
            read_buffer: ReadBuffer::Default,
            draw_buffers_explicit: false,
            fbo_dirty_mask: 0,
            dirty_listed: false,
            target_evicted: false,
            attachments_stale: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct UboBinding {
    id: u32,
    offset: usize,
    /// Range size for `bindBufferRange`; `None` means the live buffer length (`bindBufferBase`).
    size: Option<usize>,
}

/// `PACK_*` row layout for one readback, priced before the output buffer is allocated.
#[derive(Clone, Copy, Debug)]
struct PackLayout {
    /// Rows written, excluding `PACK_SKIP_ROWS`.
    h: usize,
    /// Bytes of one contiguous output row, and the padded stride between output rows.
    row_len: usize,
    stride: usize,
    /// Total bytes the caller receives, including `PACK_SKIP_*` padding.
    total: usize,
    skip_rows: usize,
    skip_pixels: usize,
}

impl PackLayout {
    /// True when the rows land contiguously, so a tight buffer is already the result.
    fn is_tight(&self) -> bool {
        self.skip_rows == 0 && self.skip_pixels == 0 && self.stride == self.row_len
    }
}

#[inline(never)]
fn empty_target() -> RenderTarget {
    RenderTarget::empty()
}

fn target_byte_estimate(width: u32, height: u32, depth: bool, stencil: bool) -> usize {
    let pixels = (width as usize).saturating_mul(height as usize);
    let color = pixels.saturating_mul(4);
    let depth_bytes = if depth { pixels.saturating_mul(4) } else { 0 };
    let stencil_bytes = if stencil { pixels } else { 0 };
    color.saturating_add(depth_bytes).saturating_add(stencil_bytes)
}

/// Repeatedly 2x2 box-filters a straight RGBA8 buffer until both edges are at most 512,
/// preserving the aspect ratio. Each halving averages the four source texels it covers.
fn box_downsample_rgba(width: u32, height: u32, src: &[u8]) -> (u32, u32, Vec<u8>) {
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
fn max_mip_levels(max_dim: u32) -> usize {
    if max_dim == 0 {
        return 1;
    }
    (u32::BITS - max_dim.leading_zeros()) as usize
}

/// `(is_float, is_depth, is_stencil, bytes_per_pixel)` for a renderbuffer internal format.
fn renderbuffer_format(internal_fmt: u32) -> Option<(bool, bool, bool, usize)> {
    let is_depth = matches!(
        internal_fmt,
        constants::DEPTH_COMPONENT16
            | constants::DEPTH_COMPONENT24
            | constants::DEPTH_COMPONENT32F
            | constants::DEPTH24_STENCIL8
            | constants::DEPTH32F_STENCIL8
    );
    let is_stencil = matches!(
        internal_fmt,
        constants::STENCIL_INDEX8
            | constants::DEPTH24_STENCIL8
            | constants::DEPTH32F_STENCIL8
    );
    let is_float = matches!(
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
    );
    let is_integer = matches!(
        internal_fmt,
        constants::R8I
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
            | constants::RGBA8I
            | constants::RGBA8UI
            | constants::RGBA16I
            | constants::RGBA16UI
            | constants::RGBA32I
            | constants::RGBA32UI
    );
    let is_color = matches!(
        internal_fmt,
        constants::RGBA8
            | constants::RGB8
            | constants::RGB565
            | constants::RGBA4
            | constants::RGB5_A1
            | constants::SRGB8_ALPHA8
            | constants::RGB10_A2
            | constants::R8
            | constants::RG8
    );
    if !(is_color || is_float || is_integer || is_depth || is_stencil) {
        return None;
    }
    let bytes = if is_depth {
        4
    } else if is_float || is_integer {
        16
    } else if is_stencil {
        1
    } else {
        4
    };
    Some((is_float || is_integer, is_depth, is_stencil, bytes))
}

/// Heap bytes retained by one stage's reflection tables, including every owned name.
fn reflection_bytes(reflection: &ShaderReflection) -> usize {
    let attributes = reflection.attributes.capacity() * size_of::<AttribDesc>()
        + reflection.attributes.iter().map(|attrib| attrib.name.len()).sum::<usize>();
    let uniforms = reflection.uniforms.capacity() * size_of::<UniformDesc>()
        + reflection
            .uniforms
            .iter()
            .map(|uniform| {
                uniform.name.len()
                    + uniform.block_name.as_ref().map_or(0, |name| name.len() + size_of::<String>())
            })
            .sum::<usize>();
    let varyings = reflection.varyings.capacity() * size_of::<VaryingDesc>()
        + reflection.varyings.iter().map(|varying| varying.name.len()).sum::<usize>();
    attributes + uniforms + varyings
}

/// Heap bytes retained by one boxed raw shader's opcode, initializer and reflection vectors.
fn raw_shader_bytes(raw: &RawShader) -> usize {
    size_of::<RawShader>()
        + raw.ops.capacity() * size_of::<Op>()
        + raw.const_inits.capacity() * size_of::<(u16, f32)>()
        + raw.uniform_inits.capacity() * size_of::<(u16, u16)>()
        + reflection_bytes(&raw.reflection)
}

/// True when an op gates a subtree, so a constant condition can fold code away.
fn is_branch_gate(op: &Op) -> bool {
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
fn fs_spec_slots(
    fs: &RawShader,
    uniforms: &[link::LinkedUniform],
    uniform_f32s: u16,
) -> Box<[u32]> {
    if !fs.ops.iter().any(|op| is_branch_gate(op) || matches!(op, crate::shader::ir::Op::Pow { .. })) {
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
fn compiled_shader_bytes(shader: &CompiledShader) -> usize {
    shader.compiled_op_bytes()
        + shader.const_pool.capacity() * size_of::<u32>()
        + reflection_bytes(&shader.reflection)
}

/// Heap bytes retained by one linked program's bytecode and link tables, names included.
fn compiled_program_bytes(program: &CompiledProgram) -> usize {
    let attributes = program.attributes.capacity() * size_of::<link::LinkedAttrib>()
        + program.attributes.iter().map(|attrib| attrib.name.len()).sum::<usize>();
    let uniforms = program.uniforms.capacity() * size_of::<link::LinkedUniform>()
        + program
            .uniforms
            .iter()
            .map(|uniform| {
                uniform.name.len() + uniform.block_name.as_ref().map_or(0, String::len)
            })
            .sum::<usize>();
    let varyings = program.varyings.capacity() * size_of::<link::LinkedVarying>()
        + program.varyings.iter().map(|varying| varying.name.len()).sum::<usize>();
    compiled_shader_bytes(&program.vs)
        + compiled_shader_bytes(&program.fs)
        + attributes
        + uniforms
        + varyings
}

/// Truncates an info log to `MAX_INFO_LOG_BYTES` without splitting a UTF-8 character.
fn truncate_info_log(mut log: String) -> String {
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
fn replace_counter_bytes(counter: &mut usize, old: usize, new: usize) {
    *counter = counter.saturating_sub(old).saturating_add(new);
}

/// Heap bytes retained by one shader object: the object itself, packed source, log and boxed IR.
fn shader_bytes(shader: &ShaderObject) -> usize {
    size_of::<ShaderObject>()
        + shader.source.heap_bytes()
        + shader.log.len()
        + shader.raw.as_deref().map_or(0, raw_shader_bytes)
}

/// Retained bytes of one buffer entry: the object itself plus its allocated capacity.
fn buffer_bytes(buffer: &BufferObject) -> usize {
    size_of::<BufferObject>() + buffer.data.capacity()
}

/// Capacity one buffer upload keeps: reuse the allocation unless it is much larger than `new_len`.
fn buffer_target_capacity(current_cap: usize, new_len: usize) -> usize {
    let shrink = new_len < current_cap / 2
        || current_cap > new_len.saturating_add(BUFFER_SHRINK_SLACK_BYTES);
    if current_cap >= new_len && !shrink {
        current_cap
    } else {
        new_len
    }
}

/// Retained bytes of one texture entry: the object itself plus every defined level.
fn texture_bytes(texture: &Texture) -> usize {
    size_of::<Texture>() + texture.byte_size()
}

/// Retained bytes of one renderbuffer entry: the object itself plus its storage.
fn renderbuffer_bytes(renderbuffer: &RenderbufferObject) -> usize {
    size_of::<RenderbufferObject>() + renderbuffer.data.len()
}

/// Retained bytes of one framebuffer entry: the object itself plus its shadow target.
fn framebuffer_bytes(framebuffer: &FramebufferObject) -> usize {
    size_of::<FramebufferObject>() + framebuffer.target.byte_size()
}

/// Object plus its two boxed sampler-unit tables, charged when a program is created.
fn program_object_bytes() -> usize {
    size_of::<ProgramObject>() + 2 * size_of::<[u32; MAX_SAMPLERS]>()
}

/// Heap bytes retained by one program object, including its linked bytecode and tables.
fn program_bytes(program: &ProgramObject) -> usize {
    let uniforms = (program.vs_uniforms.len() + program.fs_uniforms.len()) * size_of::<f32>();
    let compiled = program
        .compiled
        .as_ref()
        .map_or(0, |compiled| size_of::<CompiledProgram>() + compiled_program_bytes(compiled));
    let kernel = program
        .fast_kernel
        .as_ref()
        .map_or(0, |_| size_of::<NativeFragKernel>());
    let locations = program.locations.len() * size_of::<UniformLocationEntry>();
    let blocks = program.block_bindings.len() * size_of::<u32>();
    let attached = program.attached.len() * size_of::<u32>();
    let bound = program
        .bound_attribs
        .iter()
        .map(|(name, _)| name.len() + size_of::<u32>())
        .sum::<usize>();
    let spec = program.fs_branch_slots.len() * size_of::<u32>()
        + program.fs_spec_source.as_ref().map_or(0, |raw| raw_shader_bytes(raw))
        + program.fs_spec_cache.capacity() * size_of::<FsSpecVariant>()
        + program
            .fs_spec_cache
            .iter()
            .map(|variant| {
                variant.key.len() * size_of::<u32>()
                    + size_of::<CompiledProgram>()
                    + compiled_program_bytes(&variant.program)
                    + variant.fast_kernel.as_ref().map_or(0, |_| size_of::<NativeFragKernel>())
            })
            .sum::<usize>();
    program_object_bytes()
        + uniforms
        + compiled
        + kernel
        + locations
        + program.slab.heap_bytes()
        + blocks
        + program.vs_sampler_slots.len()
        + program.fs_sampler_slots.len()
        + (program.vs_sampler_targets.len() + program.fs_sampler_targets.len())
            * size_of::<TextureTarget>()
        + attached
        + bound
        + spec
        + program.vs_fast.as_ref().map_or(0, |kernel| kernel.heap_bytes())
        + program.log.len()
}

/// Applies one `glTexParameteri`/`glSamplerParameteri` value; `Err` carries the GL error.
fn apply_sampler_param(state: &mut SamplerState, pname: u32, param: i32) -> Result<(), u32> {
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
    if applied { Ok(()) } else { Err(constants::INVALID_ENUM) }
}

/// Stores a `TEXTURE_MAX_ANISOTROPY_EXT` level, clamped to the advertised capability.
fn set_max_anisotropy(state: &mut SamplerState, value: f32) -> Result<(), u32> {
    if !value.is_finite() || value < 1.0 {
        return Err(constants::INVALID_VALUE);
    }
    state.max_anisotropy = value.min(MAX_ANISOTROPY);
    Ok(())
}

/// GL enum for a decoded magnification/minification filter.
fn filter_gl(filter: FilterMode) -> u32 {
    match filter {
        FilterMode::Nearest => constants::NEAREST,
        FilterMode::Linear => constants::LINEAR,
    }
}

/// Combined `GL_TEXTURE_MIN_FILTER` enum for a sampler's filter and mip mode.
fn min_filter_gl(state: &SamplerState) -> u32 {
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
fn wrap_gl(wrap: WrapMode) -> u32 {
    match wrap {
        WrapMode::Repeat => constants::REPEAT,
        WrapMode::ClampToEdge => constants::CLAMP_TO_EDGE,
        WrapMode::MirroredRepeat => constants::MIRRORED_REPEAT,
    }
}

/// Which unique-vertex mapping a draw uses, so the expansion loop reads the slot directly.
#[derive(Clone, Copy)]
enum Dedup {
    /// Dense span: the cached `remap` maps each index onto its unique slot.
    Dense,
    /// High span: `dedup_remapped[position]` is the unique slot.
    Sparse,
}

/// A logical readback rect and the backing rect of the capped default buffer covering it.
#[derive(Clone, Copy)]
struct BackingRead {
    /// `[x, y, w, h]` in logical drawing-buffer pixels, as the caller asked for it.
    logical: [i32; 4],
    /// `[x, y, w, h]` in backing pixels, rounded outward so no sample is lost.
    backing: [i32; 4],
}

/// Entries a `StaticClipCache` keeps before it evicts the oldest.
const CLIP_CACHE_MAX_ENTRIES: usize = 8;
/// Total bytes a `StaticClipCache` may retain across all entries.
const CLIP_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Largest raw entry (clip stream plus indices) a single cache entry stores.
const CLIP_CACHE_MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;

/// Draw state that determines `reject_triangle_verts` output for one cached stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClipRejectKey {
    cull_mode: CullMode,
    front_face: FrontFace,
    height: u32,
    viewport: [i32; 4],
}

impl ClipRejectKey {
    fn new(state: &DrawState, height: u32) -> Self {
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
enum CachedClipStream {
    Raw,
    Culled,
}

/// One cached vertex-shader result: compact clip vertices plus the indices that made them.
#[derive(Clone, Debug, Default)]
struct ClipCacheEntry {
    key: u128,
    clip: Vec<f32>,
    stride: usize,
    indices: Vec<u32>,
    /// True when some triangle's vertices share an outside frustum half-space.
    frustum_reject: bool,
    /// Draw state `culled` was built for, or `None` before the first rejected hit.
    culled_key: Option<ClipRejectKey>,
    /// Culled copy of `clip` for `culled_key`; `None` when rejection left `clip` unchanged.
    culled: Option<Vec<f32>>,
}

impl ClipCacheEntry {
    /// Retained bytes, priced at the allocations' capacity so eviction frees what was reserved.
    fn bytes(&self) -> usize {
        self.clip.capacity().saturating_mul(size_of::<f32>())
            + self.indices.capacity().saturating_mul(size_of::<u32>())
            + self
                .culled
                .as_ref()
                .map_or(0, |culled| culled.capacity().saturating_mul(size_of::<f32>()))
    }
}

/// Bounded FIFO cache of static-draw vertex-shader output. A hit skips attribute fetch,
/// vertex shading, and clip-vertex construction for an unchanged draw.
#[derive(Clone, Debug, Default)]
struct StaticClipCache {
    entries: Vec<ClipCacheEntry>,
    bytes: usize,
}

impl StaticClipCache {
    fn position(&self, key: u128) -> Option<usize> {
        self.entries.iter().position(|entry| entry.key == key)
    }

    /// Inserts `entry`, evicting oldest entries until the entry and byte caps both hold.
    #[inline(never)]
    fn insert(&mut self, entry: ClipCacheEntry) {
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
    fn prepare_culled(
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
        self.bytes = self.bytes.saturating_sub(old_bytes).saturating_add(new_bytes);
        while self.bytes > CLIP_CACHE_MAX_BYTES && self.entries.len() > 1 {
            let Some(position) = self.entries.iter().position(|old| old.key != key) else {
                break;
            };
            let evicted = self.entries.remove(position);
            self.bytes = self.bytes.saturating_sub(evicted.bytes());
        }
        let index = self.entries.iter().position(|old| old.key == key).unwrap_or(0);
        let stream = if self.entries[index].culled.is_some() {
            CachedClipStream::Culled
        } else {
            CachedClipStream::Raw
        };
        (index, stream, true)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

/// FNV-1a 64-bit offset basis, the seed for the cache key's two independent hashes.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Domain-separation tag for a sequential index range in `ClipKey`.
const SEQ_INDICES_TAG: u64 = 0x5345_5155_454e_5449;

/// Finalizes a 64-bit value with the splitmix64 avalanche, keeping the second hash distinct.
fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// Two-hash accumulator producing the 128-bit `StaticClipCache` key.
#[derive(Clone, Copy)]
struct ClipKey {
    lo: u64,
    hi: u64,
}

impl ClipKey {
    fn new() -> Self {
        Self { lo: FNV_OFFSET_BASIS, hi: FNV_OFFSET_BASIS ^ 0x9e37_79b9_7f4a_7c15 }
    }

    fn write_u64(&mut self, value: u64) {
        self.lo = (self.lo ^ value).wrapping_mul(FNV_PRIME);
        self.hi = splitmix64(self.hi ^ value);
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(value as u64);
    }

    fn write_f32(&mut self, value: f32) {
        // Bits, not value: `-0.0` and distinct NaNs must not alias a different uniform.
        self.write_u64(value.to_bits() as u64);
    }

    fn write_f32s(&mut self, values: &[f32]) {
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

    fn write_u32s(&mut self, values: &[u32]) {
        let mut chunks = values.chunks_exact(2);
        for pair in &mut chunks {
            self.write_u64(pair[0] as u64 | ((pair[1] as u64) << 32));
        }
        if let Some(&last) = chunks.remainder().first() {
            self.write_u32(last);
        }
    }

    fn finish(self) -> u128 {
        ((self.lo as u128) << 64) | self.hi as u128
    }
}

/// Complete WebGL 1 & WebGL 2 context: objects, bindings, fixed-function state, and draws.
pub struct GlContext {
    api: GlApi,
    /// Canvas size the page asked for; `default_target` may be smaller (display-box cap).
    logical_width: u32,
    logical_height: u32,
    /// CSS box the canvas is displayed in, when the shim reported one.
    display_size: Option<(u32, u32)>,
    max_memory_bytes: usize,
    /// Opt-in quality/performance knobs; `GlQuality::exact()` by default.
    quality: GlQuality,
    /// O(1) retained-byte counter, updated on every allocation and release.
    memory_bytes: usize,
    alpha: bool,
    premultiplied_alpha: bool,
    preserve_drawing_buffer: bool,
    default_target: Box<RenderTarget>,
    dirty: bool,
    error: u32,
    next_id: u32,
    buffers: IdMap<BufferObject>,
    textures: IdMap<Texture>,
    samplers: IdMap<SamplerState>,
    renderbuffers: IdMap<RenderbufferObject>,
    framebuffers: IdMap<FramebufferObject>,
    /// Per-texture bitmask of mip levels whose whole image is still all zero bytes.
    texture_zero_levels: IdMap<u32>,
    /// FBOs with a nonzero `fbo_dirty_mask`, so a draw syncs only sampled attachments.
    dirty_fbos: Vec<u32>,
    vaos: IdMap<VertexArray>,
    shaders: IdMap<ShaderObject>,
    /// Boxed so a hash bucket stores a pointer instead of the whole program object.
    programs: IdMap<Box<ProgramObject>>,
    bound_array_buffer: u32,
    bound_uniform_buffer: u32,
    bound_copy_read_buffer: u32,
    bound_copy_write_buffer: u32,
    bound_pixel_pack_buffer: u32,
    bound_pixel_unpack_buffer: u32,
    bound_transform_feedback_buffer: u32,
    ubo_bindings: Box<[Option<UboBinding>]>,
    /// Bumped by every change that can alter a program's uniform-block inputs.
    ubo_generation: u64,
    bound_vao: u32,
    bound_read_fbo: u32,
    bound_draw_fbo: u32,
    /// `READ_BUFFER` of the default framebuffer, which has no `FramebufferObject`.
    default_read_buffer: ReadBuffer,
    bound_renderbuffer: u32,
    bound_textures: [u32; MAX_SAMPLERS],
    /// `TEXTURE_2D_ARRAY` bindings, tracked separately from the 2D/cube slot per unit.
    bound_textures_array: [u32; MAX_SAMPLERS],
    /// `TEXTURE_3D` bindings, tracked separately from the 2D/cube slot per unit.
    bound_textures_3d: [u32; MAX_SAMPLERS],
    bound_samplers: [u32; MAX_SAMPLERS],
    active_texture: u32,
    current_program: Option<u32>,
    cap_bits: u16,
    viewport: [i32; 4],
    scissor_box: [i32; 4],
    color_mask: [bool; 4],
    clear_color_value: [f32; 4],
    clear_depth_value: f32,
    clear_stencil_value: i32,
    depth_mask: bool,
    depth_func: u32,
    depth_range: [f32; 2],
    stencil_state: StencilState,
    blend_state: BlendState,
    cull_mode: u32,
    front_face: u32,
    polygon_offset_factor: f32,
    polygon_offset_units: f32,
    line_width: f32,
    unpack: UnpackParams,
    pack_alignment: usize,
    pack_row_length: usize,
    pack_skip_pixels: usize,
    pack_skip_rows: usize,
    /// Set by `force_context_loss`; every mutating and draw entry point short-circuits.
    context_lost: bool,
    rasterizer: One<Rasterizer>,
    /// Latest draw-state snapshot, filled before each draw so it never lives on the draw stack.
    draw_state: DrawState,
    vs_vm: One<ShaderVm>,
    fs_vm: One<ShaderVm>,
    vs_outputs: Vec<Lane16>,
    /// Compact clip vertices for the current pass: `5 + vary_stride` floats per vertex.
    clip_verts: ClipVerts,
    /// Compact deduped unique vertices for the current instanced pass.
    unique_verts: ClipVerts,
    /// Per-vertex frustum outcode for `unique_verts`, filled while shading when culling.
    unique_outcodes: Vec<u8>,
    used_verts: Vec<u32>,
    remap: Vec<u32>,
    /// Generation stamp per `remap` slot, so a dense draw never clears the whole table.
    remap_stamp: Vec<u32>,
    /// Open-addressed `(index, unique slot)` table for the high-span dedup path.
    dedup_keys: Vec<u32>,
    dedup_vals: Vec<u32>,
    /// Generation stamp per `dedup_keys` slot, replacing a full-table clear on every draw.
    dedup_stamp: Vec<u32>,
    /// Generation counter shared by `remap_stamp` and `dedup_stamp`; 0 means never written.
    dedup_gen: u32,
    /// Per-index unique slot, so every deduped draw reads it sequentially during expansion.
    dedup_remapped: Vec<u32>,
    /// Last dense dedup input, so repeated draws of one mesh reuse `remap` and `used_verts`.
    dedup_cached_indices: Vec<u32>,
    /// True while `remap`, `used_verts` and `dedup_remapped` match `dedup_cached_indices`.
    dedup_cache_valid: bool,
    /// Identity of the dense dedup input, when `dedup_cached_indices` came from a keyed draw.
    dedup_cache_key: Option<IndexSlice>,
    /// Active attribute `(location, input slot)` pairs, expanded per matrix column.
    active_locs: Vec<(u32, u32)>,
    /// `(program, link gen, VAO, VAO layout)` that built `active_locs` and `attribute_inst_mask`.
    attribute_layout_key: Option<AttributeLayoutKey>,
    /// Per-instance attribute slot mask built with `attribute_layout_key`.
    attribute_inst_mask: u64,
    /// `(program, link gen, VAO, VAO layout)` that built the resolved attribute tables.
    resolved_attribs_key: Option<AttributeLayoutKey>,
    /// Per-vertex and per-instance counts in the resolved attribute tables.
    resolved_attribs_counts: (usize, usize),
    index_scratch: Vec<u32>,
    /// Source identity of the decoded indices in `index_scratch`, when it came from `read_indices`.
    index_scratch_source: Option<IndexSource>,
    /// Reused 16-lane attribute inputs, so no draw builds them on stack.
    attrib_inputs: Box<[Lane16]>,
    /// Reused resolved per-vertex and per-instance attribute tables.
    per_vertex_attribs: Box<[ResolvedAttrib]>,
    per_instance_attribs: Box<[ResolvedAttrib]>,
    /// Reused uniform-block copy plan and block bases for `sync_uniform_blocks`.
    ubo_copies: Vec<UniformBlockCopy>,
    vs_block_bases: Vec<u16>,
    fs_block_bases: Vec<u16>,
    /// Reused transpose buffer for `uniform_matrix*fv` with `transpose = true`.
    uniform_scratch: Vec<f32>,
    last_vertex_batches: u32,
    /// `(program, uniform_gen)` the last `vs_vm.init_draw` ran for; `(0, 0)` means none.
    last_vs_draw: (u32, u64),
    /// The folded vertex plan and the `(program, uniform_gen)` it was built for.
    vs_plan: Option<VsPlanCache>,
    /// Reusable buffers a per-draw vertex-plan rebuild borrows instead of allocating.
    vs_scratch: VsFastScratch,
    /// Monotonic write generation assigned to `BufferObject::version` on every write.
    next_buffer_version: u64,
    /// Bumped on every successful link, so a clip-cache key misses after a relink.
    program_link_gen: u64,
    /// Vertex-shader output of unchanged static draws, so a repeat draw skips the VS.
    clip_cache: StaticClipCache,
    /// Test-only clip-cache hit count, proving a static frame reuses vertex output.
    #[cfg(test)]
    clip_cache_hits: u64,
    /// Test-only decoded-index count, proving repeated draws reuse the staged indices.
    #[cfg(test)]
    index_decodes: u64,
    /// Test-only index comparison count, proving keyed dedup skips scanning index bytes.
    #[cfg(test)]
    index_matches: u64,
    /// Test-only FBO plane hydration copies, proving zero/clear/version skips retire work.
    #[cfg(test)]
    fbo_hydrate_copies: u64,
}

/// One heap-allocated value built in place in a `Vec` buffer. Growing a one-element `Vec`
/// allocates before the value exists, so an outlined constructor writes straight into the heap
/// buffer instead of a stack temporary like `Box::new(T::new())` does.
struct One<T>(Vec<T>);

impl<T> core::ops::Deref for One<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0[0]
    }
}

impl<T> core::ops::DerefMut for One<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0[0]
    }
}

impl GlContext {
    pub fn new(config: ContextConfig) -> Result<Self, &'static str> {
        let ContextConfig {
            width,
            height,
            api,
            depth,
            stencil,
            alpha,
            premultiplied_alpha,
            preserve_drawing_buffer,
            max_memory_bytes,
        } = config;
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("framebuffer dimensions exceed MAX_TARGET_DIM");
        }
        // Check the estimate before allocating so an oversized canvas never touches the heap.
        if target_byte_estimate(width, height, depth, stencil) > max_memory_bytes {
            return Err("framebuffer exceeds max_memory_bytes");
        }
        let mut default_target = Box::new(RenderTarget::new(width, height, depth, stencil)?);
        // The default vertex array is a live object too, so it shares the same budget.
        let default_vao_bytes = size_of::<VertexArray>();
        if default_target.byte_size().saturating_add(default_vao_bytes) > max_memory_bytes {
            return Err("framebuffer exceeds max_memory_bytes");
        }
        if !alpha {
            default_target.force_opaque_alpha();
        }
        let memory_bytes = default_target.byte_size().saturating_add(default_vao_bytes);
        let mut vaos = IdMap::default();
        vaos.insert(0, VertexArray::default());
        let rasterizer = Self::boxed_rasterizer(max_memory_bytes);
        Ok(Self {
            api,
            logical_width: width,
            logical_height: height,
            display_size: None,
            max_memory_bytes,
            quality: GlQuality::exact(),
            memory_bytes,
            alpha,
            premultiplied_alpha,
            preserve_drawing_buffer,
            default_target,
            dirty: true,
            error: constants::NO_ERROR,
            next_id: 1,
            buffers: IdMap::default(),
            textures: IdMap::default(),
            samplers: IdMap::default(),
            renderbuffers: IdMap::default(),
            framebuffers: IdMap::default(),
            texture_zero_levels: IdMap::default(),
            dirty_fbos: Vec::new(),
            vaos,
            shaders: IdMap::default(),
            programs: IdMap::default(),
            bound_array_buffer: 0,
            bound_uniform_buffer: 0,
            bound_copy_read_buffer: 0,
            bound_copy_write_buffer: 0,
            bound_pixel_pack_buffer: 0,
            bound_pixel_unpack_buffer: 0,
            bound_transform_feedback_buffer: 0,
            ubo_bindings: vec![None; MAX_UBO_BINDINGS].into_boxed_slice(),
            ubo_generation: 1,
            bound_vao: 0,
            bound_read_fbo: 0,
            bound_draw_fbo: 0,
            default_read_buffer: ReadBuffer::Default,
            bound_renderbuffer: 0,
            bound_textures: [0; MAX_SAMPLERS],
            bound_textures_array: [0; MAX_SAMPLERS],
            bound_textures_3d: [0; MAX_SAMPLERS],
            bound_samplers: [0; MAX_SAMPLERS],
            active_texture: constants::TEXTURE0,
            current_program: None,
            cap_bits: 0,
            viewport: [0, 0, width as i32, height as i32],
            scissor_box: [0, 0, width as i32, height as i32],
            color_mask: [true; 4],
            clear_color_value: [0.0; 4],
            clear_depth_value: 1.0,
            clear_stencil_value: 0,
            depth_mask: true,
            depth_func: constants::LESS,
            depth_range: [0.0, 1.0],
            stencil_state: StencilState::default(),
            blend_state: BlendState::default(),
            cull_mode: constants::BACK,
            front_face: constants::CCW,
            polygon_offset_factor: 0.0,
            polygon_offset_units: 0.0,
            line_width: 1.0,
            unpack: UnpackParams::default(),
            pack_alignment: 4,
            pack_row_length: 0,
            pack_skip_pixels: 0,
            pack_skip_rows: 0,
            context_lost: false,
            rasterizer,
            draw_state: DrawState::default(),
            vs_vm: Self::boxed_shader_vm(),
            fs_vm: Self::boxed_shader_vm(),
            vs_outputs: Vec::new(),
            clip_verts: ClipVerts::new(),
            unique_verts: ClipVerts::new(),
            unique_outcodes: Vec::new(),
            used_verts: Vec::new(),
            remap: Vec::new(),
            remap_stamp: Vec::new(),
            dedup_keys: Vec::new(),
            dedup_vals: Vec::new(),
            dedup_stamp: Vec::new(),
            dedup_gen: 0,
            dedup_remapped: Vec::new(),
            dedup_cached_indices: Vec::new(),
            dedup_cache_valid: false,
            dedup_cache_key: None,
            active_locs: Vec::new(),
            attribute_layout_key: None,
            attribute_inst_mask: 0,
            resolved_attribs_key: None,
            resolved_attribs_counts: (0, 0),
            index_scratch: Vec::new(),
            index_scratch_source: None,
            attrib_inputs: vec![Lane16::zero(); MAX_ATTRIB_SLOTS].into_boxed_slice(),
            per_vertex_attribs: vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS]
                .into_boxed_slice(),
            per_instance_attribs: vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS]
                .into_boxed_slice(),
            ubo_copies: Vec::new(),
            vs_block_bases: Vec::new(),
            fs_block_bases: Vec::new(),
            uniform_scratch: Vec::new(),
            last_vertex_batches: 0,
            last_vs_draw: (0, 0),
            vs_plan: None,
            vs_scratch: VsFastScratch::default(),
            next_buffer_version: 0,
            program_link_gen: 0,
            clip_cache: StaticClipCache::default(),
            #[cfg(test)]
            clip_cache_hits: 0,
            #[cfg(test)]
            index_decodes: 0,
            #[cfg(test)]
            index_matches: 0,
            #[cfg(test)]
            fbo_hydrate_copies: 0,
        })
    }

    /// Allocates a capped rasterizer directly in its heap buffer, off the caller's stack frame.
    #[inline(never)]
    fn boxed_rasterizer(max_memory_bytes: usize) -> One<Rasterizer> {
        let ctor = core::hint::black_box(Rasterizer::new as fn() -> Rasterizer);
        let mut storage = Vec::with_capacity(1);
        storage.resize_with(1, || ctor());
        let mut rasterizer = One(storage);
        rasterizer.set_max_scratch_bytes(max_memory_bytes);
        rasterizer
    }

    /// Allocates a fresh shader VM directly in its heap buffer, off the caller's stack frame.
    #[inline(never)]
    fn boxed_shader_vm() -> One<ShaderVm> {
        let ctor = core::hint::black_box(ShaderVm::new as fn() -> ShaderVm);
        let mut storage = Vec::with_capacity(1);
        storage.resize_with(1, || ctor());
        One(storage)
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn set_error(&mut self, code: u32) {
        if self.error == constants::NO_ERROR {
            self.error = code;
        }
    }

    /// Invalidates every program's cached uniform-block copy.
    fn bump_ubo_generation(&mut self) {
        self.ubo_generation = self.ubo_generation.wrapping_add(1).max(1);
    }

    /// Assigns `id` a fresh write generation, so a clip-cache key misses after the write.
    fn bump_buffer_version(&mut self, id: u32) {
        self.next_buffer_version = self.next_buffer_version.wrapping_add(1).max(1);
        let version = self.next_buffer_version;
        if let Some(buffer) = self.buffers.get_mut(&id) {
            buffer.version = version;
        }
    }

    /// Bumps the UBO generation only when `id` can feed a uniform block.
    fn note_buffer_mutation(&mut self, id: u32, target: u32) {
        let bound_ubo = self.ubo_bindings.iter().flatten().any(|binding| binding.id == id);
        if target == constants::UNIFORM_BUFFER || bound_ubo {
            self.bump_ubo_generation();
        }
    }

    /// Marks one mip level of `id` as all zero or no longer known zero.
    #[inline(never)]
    fn set_texture_level_zero(&mut self, id: u32, level: usize, zero: bool) {
        if level >= MAX_TEXTURE_MIP_LEVELS {
            return;
        }
        if let Some(slot) = self.texture_zero_levels.get_mut(&id) {
            if zero {
                *slot |= 1u32 << level;
            } else {
                *slot &= !(1u32 << level);
            }
        }
    }

    /// Replaces the whole zero-level mask of `id` after a storage or mipmap change.
    #[inline(never)]
    fn set_texture_zero_levels(&mut self, id: u32, levels: usize, zero: bool) {
        let mask = if !zero {
            0
        } else if levels >= MAX_TEXTURE_MIP_LEVELS {
            u32::MAX
        } else if levels == 0 {
            0
        } else {
            (1u32 << levels) - 1
        };
        if let Some(slot) = self.texture_zero_levels.get_mut(&id) {
            *slot = mask;
        }
    }

    fn texture_level_is_zero(&self, id: u32, level: usize) -> bool {
        level < MAX_TEXTURE_MIP_LEVELS
            && self
                .texture_zero_levels
                .get(&id)
                .is_some_and(|mask| mask & (1u32 << level) != 0)
    }

    /// True when an attachment's stored image is known to be all zero bytes.
    fn attachment_is_zero(&self, attachment: Attachment) -> bool {
        match attachment {
            Attachment::Texture { id, level, .. } => {
                self.texture_level_is_zero(id, level.max(0) as usize)
            }
            Attachment::Renderbuffer { id } => {
                self.renderbuffers.get(&id).is_some_and(|rb| rb.zeroed)
            }
        }
    }

    #[inline(never)]
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            self.set_error(constants::INVALID_VALUE);
            return Err("framebuffer dimensions exceed MAX_TARGET_DIM");
        }
        let (bw, bh) = self.backing_dimensions_for(width, height);
        if !self.default_target_fits(bw, bh) {
            self.set_error(constants::OUT_OF_MEMORY);
            return Err("framebuffer exceeds max_memory_bytes");
        }
        self.default_target_resize(bw, bh)?;
        // Canvas dimension assignment resets the drawing buffer even when the size is unchanged.
        let color = if self.alpha { [0.0, 0.0, 0.0, 0.0] } else { [0.0, 0.0, 0.0, 1.0] };
        self.default_target.clear_color(color, [true; 4], None);
        self.default_target.clear_depth(1.0, true, None);
        self.default_target.clear_stencil(0, 0xFF, None);
        self.dirty = true;
        self.clip_cache.clear();
        self.logical_width = width;
        self.logical_height = height;
        self.viewport = [0, 0, width as i32, height as i32];
        self.scissor_box = [0, 0, width as i32, height as i32];
        Ok(())
    }

    /// Reports the CSS box the canvas occupies, so a `clamp_to_display_box` context paints
    /// no more backing pixels than the box can show. `0` in either axis clears the cap.
    pub fn set_display_size(&mut self, width: u32, height: u32) {
        let previous = self.display_size;
        self.display_size = if width > 0 && height > 0 { Some((width, height)) } else { None };
        let (bw, bh) = self.backing_dimensions();
        if (bw, bh) == (self.default_target.width, self.default_target.height) {
            return;
        }
        if self.default_target_resize(bw, bh).is_err() {
            // Keeping the previous cap leaves `display_size` and the backing plane in step.
            self.display_size = previous;
        }
    }

    /// Backing size the default drawing buffer should have for a `logical` canvas size.
    fn backing_dimensions_for(&self, width: u32, height: u32) -> (u32, u32) {
        match self.display_size {
            Some((dw, dh)) if self.quality.clamp_to_display_box => {
                (width.min(dw).max(1), height.min(dh).max(1))
            }
            _ => (width, height),
        }
    }

    /// Backing size the default drawing buffer should have right now.
    fn backing_dimensions(&self) -> (u32, u32) {
        self.backing_dimensions_for(self.logical_width, self.logical_height)
    }

    /// True when resizing the default drawing buffer to `(width, height)` fits the budget.
    fn default_target_fits(&self, width: u32, height: u32) -> bool {
        let old = self.default_target.byte_size();
        let new = target_byte_estimate(
            width,
            height,
            self.default_target.depth.is_some(),
            self.default_target.stencil.is_some(),
        );
        self.memory_used_bytes().saturating_sub(old).saturating_add(new)
            <= self.max_memory_bytes
    }

    /// Reallocates the default drawing buffer, keeping the byte counter and alpha invariant.
    fn default_target_resize(&mut self, width: u32, height: u32) -> Result<(), &'static str> {
        let old = self.default_target.byte_size();
        self.default_target.resize(width, height)?;
        if !self.alpha {
            // The fresh plane is zero-filled, so restore the opaque invariant before any read.
            self.default_target.force_opaque_alpha();
        }
        let resized = self.default_target.byte_size();
        self.adjust_memory(old, resized);
        self.dirty = true;
        Ok(())
    }

    pub fn framebuffer_rgba8(&self) -> &[u8] {
        self.default_target.primary_rgba8().unwrap_or(&[])
    }

    /// Backing size of the default drawing buffer, matching `framebuffer_rgba8()` length.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.default_target.width, self.default_target.height)
    }

    /// Canvas size the page asked for, which is also the coordinate space of viewport and
    /// scissor boxes; it differs from `dimensions()` only under a display-box cap.
    pub fn logical_dimensions(&self) -> (u32, u32) {
        (self.logical_width, self.logical_height)
    }

    /// Installs the quality knobs, propagating the raster toggle immediately.
    pub fn set_quality(&mut self, quality: GlQuality) {
        self.quality = quality;
        self.rasterizer.set_vrs_2x2(quality.vrs_2x2);
    }

    /// The active quality knobs.
    pub fn quality(&self) -> GlQuality {
        self.quality
    }

    /// Largest power-of-two square side allocatable as an RGBA8 plane within half the budget.
    fn max_allocatable_side(&self) -> u32 {
        let budget = self.max_memory_bytes / 2;
        let mut side = 1u32;
        while side < MAX_TEXTURE_DIM {
            let next = side * 2;
            let bytes = (next as usize).saturating_mul(next as usize).saturating_mul(4);
            if bytes > budget {
                break;
            }
            side = next;
        }
        side
    }

    /// Largest power-of-two cube side whose six RGBA8 faces fit half the budget.
    fn max_cube_side(&self) -> u32 {
        let budget = self.max_memory_bytes / 2;
        let mut side = 1u32;
        while side < MAX_TEXTURE_DIM {
            let next = side * 2;
            let bytes =
                (next as usize).saturating_mul(next as usize).saturating_mul(4).saturating_mul(6);
            if bytes > budget {
                break;
            }
            side = next;
        }
        side
    }

    /// Largest power-of-two 3D side whose RGBA8 volume fits half the budget.
    fn max_allocatable_3d_side(&self) -> u32 {
        let budget = self.max_memory_bytes / 2;
        let mut side = 1u32;
        while side < MAX_TEXTURE_DIM {
            let next = side * 2;
            let bytes = (next as usize)
                .saturating_mul(next as usize)
                .saturating_mul(next as usize)
                .saturating_mul(4);
            if bytes > budget {
                break;
            }
            side = next;
        }
        side
    }

    /// The stored context attributes, so the shim never keeps a second copy.
    pub fn get_context_attributes(&self) -> ContextConfig {
        ContextConfig {
            width: self.logical_width,
            height: self.logical_height,
            api: self.api,
            depth: self.default_target.depth.is_some(),
            stencil: self.default_target.stencil.is_some(),
            alpha: self.alpha,
            premultiplied_alpha: self.premultiplied_alpha,
            preserve_drawing_buffer: self.preserve_drawing_buffer,
            max_memory_bytes: self.max_memory_bytes,
        }
    }

    /// Answers `glGetParameter` from the same limits and state enforcement uses.
    pub fn get_parameter(&mut self, pname: u32) -> ParameterValue {
        // A lost context reports nothing; the shim returns null without setting an error.
        if self.context_lost {
            return ParameterValue::Unsupported;
        }
        match pname {
            constants::MAX_TEXTURE_SIZE | constants::MAX_RENDERBUFFER_SIZE => {
                ParameterValue::Int(self.max_allocatable_side() as i32)
            }
            constants::MAX_CUBE_MAP_TEXTURE_SIZE => {
                ParameterValue::Int(self.max_cube_side() as i32)
            }
            constants::MAX_VIEWPORT_DIMS => {
                let side = self.max_allocatable_side() as i32;
                ParameterValue::Ints(vec![side, side])
            }
            constants::UNPACK_ALIGNMENT => ParameterValue::Int(self.unpack.alignment as i32),
            constants::PACK_ALIGNMENT => ParameterValue::Int(self.pack_alignment as i32),
            constants::MAX_VERTEX_ATTRIBS => ParameterValue::Int(MAX_VERTEX_ATTRIBS as i32),
            constants::MAX_VERTEX_UNIFORM_VECTORS => {
                ParameterValue::Int(MAX_VERTEX_UNIFORM_VECTORS as i32)
            }
            constants::MAX_FRAGMENT_UNIFORM_VECTORS => {
                ParameterValue::Int(MAX_FRAGMENT_UNIFORM_VECTORS as i32)
            }
            constants::MAX_VARYING_VECTORS => {
                ParameterValue::Int((MAX_VARYING_SLOTS / 4) as i32)
            }
            constants::MAX_TEXTURE_IMAGE_UNITS
            | constants::MAX_VERTEX_TEXTURE_IMAGE_UNITS
            | constants::MAX_COMBINED_TEXTURE_IMAGE_UNITS => {
                ParameterValue::Int(MAX_SAMPLERS as i32)
            }
            constants::MAX_DRAW_BUFFERS | constants::MAX_COLOR_ATTACHMENTS => {
                ParameterValue::Int(MAX_MRT_OUTPUTS as i32)
            }
            constants::MAX_UNIFORM_BUFFER_BINDINGS => {
                ParameterValue::Int(MAX_UBO_BINDINGS as i32)
            }
            constants::MAX_3D_TEXTURE_SIZE => {
                ParameterValue::Int(self.max_allocatable_3d_side() as i32)
            }
            constants::MAX_ARRAY_TEXTURE_LAYERS => {
                ParameterValue::Int(MAX_ARRAY_TEXTURE_LAYERS as i32)
            }
            constants::MAX_SAMPLES => ParameterValue::Int(MAX_SAMPLES as i32),
            constants::MAX_UNIFORM_BLOCK_SIZE => ParameterValue::Int(MAX_UNIFORM_BLOCK_SIZE),
            constants::MAX_COMBINED_UNIFORM_BLOCKS
            | constants::MAX_VERTEX_UNIFORM_BLOCKS
            | constants::MAX_FRAGMENT_UNIFORM_BLOCKS => {
                ParameterValue::Int(MAX_UBO_BINDINGS as i32)
            }
            constants::MAX_ELEMENTS_VERTICES | constants::MAX_ELEMENTS_INDICES => {
                ParameterValue::Int(MAX_ELEMENTS)
            }
            constants::MAX_TEXTURE_LOD_BIAS => ParameterValue::Float(MAX_TEXTURE_LOD_BIAS),
            constants::MAX_TEXTURE_MAX_ANISOTROPY_EXT => {
                ParameterValue::Float(MAX_ANISOTROPY)
            }
            constants::UNIFORM_BUFFER_OFFSET_ALIGNMENT => {
                ParameterValue::Int(UNIFORM_BUFFER_OFFSET_ALIGNMENT)
            }
            constants::VIEWPORT => ParameterValue::Ints(self.viewport.to_vec()),
            constants::SCISSOR_BOX => ParameterValue::Ints(self.scissor_box.to_vec()),
            constants::COLOR_CLEAR_VALUE => {
                ParameterValue::Floats(self.clear_color_value.to_vec())
            }
            constants::BLEND_COLOR => {
                ParameterValue::Floats(self.blend_state.constant_color.to_vec())
            }
            constants::DEPTH_CLEAR_VALUE => ParameterValue::Float(self.clear_depth_value),
            constants::STENCIL_CLEAR_VALUE => ParameterValue::Int(self.clear_stencil_value),
            constants::DEPTH_RANGE => ParameterValue::Floats(self.depth_range.to_vec()),
            constants::BLEND
            | constants::DEPTH_TEST
            | constants::CULL_FACE
            | constants::SCISSOR_TEST
            | constants::STENCIL_TEST
            | constants::DITHER
            | constants::POLYGON_OFFSET_FILL => ParameterValue::Bool(self.is_enabled(pname)),
            constants::DEPTH_WRITEMASK => ParameterValue::Bool(self.depth_mask),
            constants::COLOR_WRITEMASK => ParameterValue::BoolArray(self.color_mask.to_vec()),
            constants::ARRAY_BUFFER_BINDING => {
                ParameterValue::Int(self.bound_array_buffer as i32)
            }
            constants::ELEMENT_ARRAY_BUFFER_BINDING => ParameterValue::Int(
                self.vaos.get(&self.bound_vao).map_or(0, |v| v.element_buffer) as i32,
            ),
            // `VERTEX_ARRAY_BINDING` (0x85B5) is the default VAO id 0 when none is bound.
            0x85B5 => ParameterValue::Int(self.bound_vao as i32),
            constants::RENDERBUFFER_BINDING => {
                ParameterValue::Int(self.bound_renderbuffer as i32)
            }
            constants::ACTIVE_TEXTURE => ParameterValue::Int(self.active_texture as i32),
            constants::TEXTURE_BINDING_2D => {
                ParameterValue::Int(self.texture_binding(TextureTarget::Tex2D) as i32)
            }
            constants::TEXTURE_BINDING_CUBE_MAP => {
                ParameterValue::Int(self.texture_binding(TextureTarget::CubeMap) as i32)
            }
            constants::TEXTURE_BINDING_2D_ARRAY => {
                ParameterValue::Int(self.texture_binding(TextureTarget::Tex2DArray) as i32)
            }
            constants::TEXTURE_BINDING_3D => {
                ParameterValue::Int(self.texture_binding(TextureTarget::Tex3D) as i32)
            }
            constants::SAMPLES => ParameterValue::Int(0),
            constants::IMPLEMENTATION_COLOR_READ_FORMAT => {
                ParameterValue::Int(constants::RGBA as i32)
            }
            constants::IMPLEMENTATION_COLOR_READ_TYPE => {
                ParameterValue::Int(constants::UNSIGNED_BYTE as i32)
            }
            constants::CURRENT_PROGRAM => {
                ParameterValue::Int(self.current_program.unwrap_or(0) as i32)
            }
            constants::FRAMEBUFFER_BINDING => ParameterValue::Int(self.bound_draw_fbo as i32),
            constants::READ_FRAMEBUFFER_BINDING => ParameterValue::Int(self.bound_read_fbo as i32),
            constants::VERSION => ParameterValue::String(
                match self.api {
                    GlApi::WebGl1 => "WebGL 1.0 (kitesurf)",
                    GlApi::WebGl2 => "WebGL 2.0 (kitesurf)",
                }
                .to_string(),
            ),
            constants::SHADING_LANGUAGE_VERSION => ParameterValue::String(
                match self.api {
                    GlApi::WebGl1 => "WebGL GLSL ES 1.0 (kitesurf)",
                    GlApi::WebGl2 => "WebGL GLSL ES 3.00 (kitesurf)",
                }
                .to_string(),
            ),
            constants::RENDERER => ParameterValue::String("kitesurf-webgl".to_string()),
            constants::VENDOR => ParameterValue::String("Cloudflare".to_string()),
            constants::ALPHA_BITS => ParameterValue::Int(if self.alpha { 8 } else { 0 }),
            constants::DEPTH_BITS => {
                ParameterValue::Int(if self.default_target.depth.is_some() { 24 } else { 0 })
            }
            constants::STENCIL_BITS => {
                ParameterValue::Int(if self.default_target.stencil.is_some() { 8 } else { 0 })
            }
            _ => {
                // An unknown pname is `INVALID_ENUM` in WebGL, so the shim never invents a value.
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// True after `force_context_loss` until `restore_context`.
    pub fn is_context_lost(&self) -> bool {
        self.context_lost
    }

    /// `glGetTexParameter` for the texture bound to `target_gl` on the active unit.
    pub fn get_tex_parameter(&mut self, target_gl: u32, pname: u32) -> ParameterValue {
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        }
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        }
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        let state = tex.sampler;
        match pname {
            constants::TEXTURE_MIN_FILTER => {
                ParameterValue::Int(min_filter_gl(&state) as i32)
            }
            constants::TEXTURE_MAG_FILTER => {
                ParameterValue::Int(filter_gl(state.mag_filter) as i32)
            }
            constants::TEXTURE_WRAP_S => ParameterValue::Int(wrap_gl(state.wrap_s) as i32),
            constants::TEXTURE_WRAP_T => ParameterValue::Int(wrap_gl(state.wrap_t) as i32),
            constants::TEXTURE_WRAP_R => ParameterValue::Int(wrap_gl(state.wrap_r) as i32),
            constants::TEXTURE_BASE_LEVEL => ParameterValue::Int(state.base_level as i32),
            constants::TEXTURE_MAX_LEVEL => ParameterValue::Int(state.max_level as i32),
            constants::TEXTURE_MIN_LOD => ParameterValue::Float(state.min_lod),
            constants::TEXTURE_MAX_LOD => ParameterValue::Float(state.max_lod),
            constants::TEXTURE_COMPARE_MODE => ParameterValue::Int(state.compare_mode as i32),
            constants::TEXTURE_COMPARE_FUNC => ParameterValue::Int(state.compare_func as i32),
            constants::TEXTURE_MAX_ANISOTROPY_EXT => {
                ParameterValue::Float(state.max_anisotropy)
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `glGetBufferParameter` for the buffer bound to `target_gl`.
    pub fn get_buffer_parameter(&mut self, target_gl: u32, pname: u32) -> ParameterValue {
        if !Self::is_buffer_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        }
        let id = self.buffer_for_target(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        }
        let Some(buffer) = self.buffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        match pname {
            constants::BUFFER_SIZE => {
                ParameterValue::Int(buffer.data.len().min(i32::MAX as usize) as i32)
            }
            // The command buffer carries no usage hint, so every store reports `STATIC_DRAW`.
            constants::BUFFER_USAGE => ParameterValue::Int(constants::STATIC_DRAW as i32),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `glGetRenderbufferParameter` for the bound renderbuffer.
    pub fn get_renderbuffer_parameter(
        &mut self,
        target_gl: u32,
        pname: u32,
    ) -> ParameterValue {
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        }
        let id = self.bound_renderbuffer;
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        }
        let Some(rb) = self.renderbuffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        match pname {
            constants::RENDERBUFFER_WIDTH => ParameterValue::Int(rb.width as i32),
            constants::RENDERBUFFER_HEIGHT => ParameterValue::Int(rb.height as i32),
            constants::RENDERBUFFER_INTERNAL_FORMAT => {
                ParameterValue::Int(rb.internal_fmt as i32)
            }
            constants::RENDERBUFFER_SAMPLES => ParameterValue::Int(rb.samples as i32),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `glGetFramebufferAttachmentParameter` for the bound read/draw framebuffer.
    pub fn get_framebuffer_attachment_parameter(
        &mut self,
        target_gl: u32,
        attachment: u32,
        pname: u32,
    ) -> ParameterValue {
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        };
        if fbo_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        }
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        let slot = match attachment {
            constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3 => {
                fbo.colors[(attachment - constants::COLOR_ATTACHMENT0) as usize]
            }
            constants::DEPTH_ATTACHMENT => fbo.depth,
            constants::STENCIL_ATTACHMENT => fbo.stencil,
            constants::DEPTH_STENCIL_ATTACHMENT => fbo.depth.or(fbo.stencil),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return ParameterValue::Unsupported;
            }
        };
        let Some(slot) = slot else {
            // An unattached point reports NONE only for the object-type query.
            return match pname {
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => {
                    ParameterValue::Int(constants::NONE as i32)
                }
                _ => {
                    self.set_error(constants::INVALID_OPERATION);
                    ParameterValue::Unsupported
                }
            };
        };
        match pname {
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => ParameterValue::Int(match slot {
                Attachment::Texture { .. } => constants::TEXTURE as i32,
                Attachment::Renderbuffer { .. } => constants::RENDERBUFFER as i32,
            }),
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => ParameterValue::Int(match slot {
                Attachment::Texture { id, .. } | Attachment::Renderbuffer { id } => id as i32,
            }),
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL => match slot {
                Attachment::Texture { level, .. } => ParameterValue::Int(level),
                Attachment::Renderbuffer { .. } => {
                    self.set_error(constants::INVALID_OPERATION);
                    ParameterValue::Unsupported
                }
            },
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE => match slot {
                Attachment::Texture { id, face, .. } => {
                    let is_cube = self
                        .textures
                        .get(&id)
                        .is_some_and(|t| t.target == TextureTarget::CubeMap);
                    if is_cube {
                        ParameterValue::Int(
                            (constants::TEXTURE_CUBE_MAP_POSITIVE_X + face as u32) as i32,
                        )
                    } else {
                        ParameterValue::Int(constants::NONE as i32)
                    }
                }
                Attachment::Renderbuffer { .. } => {
                    self.set_error(constants::INVALID_OPERATION);
                    ParameterValue::Unsupported
                }
            },
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER => match slot {
                Attachment::Texture { layer, .. } => ParameterValue::Int(layer as i32),
                Attachment::Renderbuffer { .. } => {
                    self.set_error(constants::INVALID_OPERATION);
                    ParameterValue::Unsupported
                }
            },
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => {
                let srgb = match slot {
                    Attachment::Texture { id, level, face, .. } => self
                        .textures
                        .get(&id)
                        .and_then(|t| t.level_format(face, level.max(0) as usize))
                        .is_some_and(TexFormat::is_srgb),
                    Attachment::Renderbuffer { .. } => false,
                };
                ParameterValue::Int(if srgb { constants::SRGB } else { constants::LINEAR } as i32)
            }
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE => {
                let is_float = match slot {
                    Attachment::Texture { id, level, face, .. } => self
                        .textures
                        .get(&id)
                        .and_then(|t| t.level_format(face, level.max(0) as usize))
                        .is_some_and(TexFormat::is_float),
                    Attachment::Renderbuffer { id } => {
                        self.renderbuffers.get(&id).is_some_and(|r| r.is_float)
                    }
                };
                let ty = if is_float { constants::FLOAT } else { constants::UNSIGNED_NORMALIZED };
                ParameterValue::Int(ty as i32)
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// Simulates `WEBGL_lose_context.loseContext()`; draws and mutators become no-ops.
    pub fn force_context_loss(&mut self) {
        self.context_lost = true;
        self.error = constants::CONTEXT_LOST_WEBGL;
        self.dirty = true;
    }

    /// Simulates `WEBGL_lose_context.restoreContext()`: the flag clears and polling resumes.
    pub fn restore_context(&mut self) {
        self.context_lost = false;
        self.error = constants::NO_ERROR;
        self.dirty = true;
    }

    /// True while the context is lost, so an entry point can short-circuit before mutating.
    fn lost(&self) -> bool {
        self.context_lost
    }

    /// The extensions this renderer implements, per API version, as `getSupportedExtensions`.
    pub fn get_supported_extensions(&self) -> &'static [&'static str] {
        match self.api {
            GlApi::WebGl1 => WEBGL1_EXTENSIONS,
            GlApi::WebGl2 => WEBGL2_EXTENSIONS,
        }
    }

    /// Answers `getShaderPrecisionFormat` from the fixed ES 3.00 precision table.
    pub fn get_shader_precision_format(
        &mut self,
        shader_type: u32,
        precision_type: u32,
    ) -> Option<(i32, i32, i32)> {
        if !matches!(shader_type, constants::VERTEX_SHADER | constants::FRAGMENT_SHADER) {
            self.set_error(constants::INVALID_ENUM);
            return None;
        }
        match precision_type {
            constants::LOW_FLOAT | constants::MEDIUM_FLOAT | constants::HIGH_FLOAT => {
                Some((127, 127, 23))
            }
            constants::LOW_INT | constants::MEDIUM_INT | constants::HIGH_INT => Some((31, 30, 0)),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                None
            }
        }
    }

    pub fn memory_used_bytes(&self) -> usize {
        self.memory_bytes
    }

    /// Replaces `old` retained bytes with `new` in the O(1) counter.
    fn adjust_memory(&mut self, old: usize, new: usize) {
        replace_counter_bytes(&mut self.memory_bytes, old, new);
    }

    /// Charges one registry entry, refusing it with `OUT_OF_MEMORY` when it would pass the cap.
    fn reserve_entry(&mut self, bytes: usize) -> bool {
        if self.memory_bytes.saturating_add(bytes) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        self.memory_bytes = self.memory_bytes.saturating_add(bytes);
        true
    }

    /// Clears the default framebuffer after compositing unless `preserveDrawingBuffer` is set.
    pub fn end_frame(&mut self) {
        if self.preserve_drawing_buffer {
            return;
        }
        let color = if self.alpha { [0.0, 0.0, 0.0, 0.0] } else { [0.0, 0.0, 0.0, 1.0] };
        self.default_target.clear_color(color, [true; 4], None);
        self.default_target.clear_depth(1.0, true, None);
        self.default_target.clear_stencil(0, 0xFF, None);
        // The buffer is now blank, so a tick that draws nothing composites nothing.
        self.dirty = false;
    }

    /// Total live GL objects across every registry, for the `MAX_LIVE_OBJECTS` cap.
    fn live_object_count(&self) -> usize {
        self.buffers.len()
            + self.textures.len()
            + self.samplers.len()
            + self.renderbuffers.len()
            + self.framebuffers.len()
            + self.vaos.len()
            + self.shaders.len()
            + self.programs.len()
    }

    /// Rejects a new object when the context already holds `MAX_LIVE_OBJECTS`.
    fn object_limit_reached(&mut self) -> bool {
        if self.live_object_count() >= MAX_LIVE_OBJECTS {
            self.set_error(constants::OUT_OF_MEMORY);
            return true;
        }
        false
    }

    pub fn get_error(&mut self) -> u32 {
        // A lost context reports CONTEXT_LOST_WEBGL until it is restored.
        if self.context_lost {
            return constants::CONTEXT_LOST_WEBGL;
        }
        let code = self.error;
        self.error = constants::NO_ERROR;
        code
    }

    #[inline(never)]
    pub fn take_dirty(&mut self) -> bool {
        // The frame's writes have been consumed, so the next frame starts with a clean rect.
        self.default_target.clear_frame_dirty_tiles();
        core::mem::take(&mut self.dirty)
    }

    /// Top-down `[x, y, w, h]` enclosing every 32x32 tile the frame wrote, clamped to the
    /// drawing buffer, or `None` when no tile was touched. Read it before `take_dirty`.
    pub fn frame_dirty_rect(&self) -> Option<[u32; 4]> {
        self.default_target.frame_dirty_rect()
    }

    fn buffer_for_target(&self, target: u32) -> u32 {
        match target {
            constants::ARRAY_BUFFER => self.bound_array_buffer,
            constants::ELEMENT_ARRAY_BUFFER => {
                self.vaos.get(&self.bound_vao).map_or(0, |v| v.element_buffer)
            }
            constants::UNIFORM_BUFFER => self.bound_uniform_buffer,
            constants::COPY_READ_BUFFER => self.bound_copy_read_buffer,
            constants::COPY_WRITE_BUFFER => self.bound_copy_write_buffer,
            constants::PIXEL_PACK_BUFFER => self.bound_pixel_pack_buffer,
            constants::PIXEL_UNPACK_BUFFER => self.bound_pixel_unpack_buffer,
            constants::TRANSFORM_FEEDBACK_BUFFER => self.bound_transform_feedback_buffer,
            _ => 0,
        }
    }

    fn is_buffer_target(target: u32) -> bool {
        matches!(
            target,
            constants::ARRAY_BUFFER
                | constants::ELEMENT_ARRAY_BUFFER
                | constants::UNIFORM_BUFFER
                | constants::COPY_READ_BUFFER
                | constants::COPY_WRITE_BUFFER
                | constants::PIXEL_PACK_BUFFER
                | constants::PIXEL_UNPACK_BUFFER
                | constants::TRANSFORM_FEEDBACK_BUFFER
        )
    }

    pub fn create_buffer(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<BufferObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.buffers.insert(id, BufferObject::default());
        id
    }

    #[inline(never)]
    pub fn delete_buffer(&mut self, id: u32) {
        self.clip_cache.clear();
        let removed = self.buffers.remove(&id).map_or(0, |b| buffer_bytes(&b));
        self.adjust_memory(removed, 0);
        if self.bound_array_buffer == id {
            self.bound_array_buffer = 0;
        }
        if self.bound_uniform_buffer == id {
            self.bound_uniform_buffer = 0;
        }
        if self.bound_copy_read_buffer == id {
            self.bound_copy_read_buffer = 0;
        }
        if self.bound_copy_write_buffer == id {
            self.bound_copy_write_buffer = 0;
        }
        if self.bound_pixel_pack_buffer == id {
            self.bound_pixel_pack_buffer = 0;
        }
        if self.bound_pixel_unpack_buffer == id {
            self.bound_pixel_unpack_buffer = 0;
        }
        if self.bound_transform_feedback_buffer == id {
            self.bound_transform_feedback_buffer = 0;
        }
        for vao in self.vaos.values_mut() {
            if vao.element_buffer == id {
                vao.element_buffer = 0;
            }
            for attrib in &mut vao.attribs {
                if attrib.buffer == id {
                    attrib.buffer = 0;
                }
            }
        }
        for binding in self.ubo_bindings.iter_mut() {
            if binding.is_some_and(|b| b.id == id) {
                *binding = None;
            }
        }
        self.bump_ubo_generation();
    }

    pub fn bind_buffer(&mut self, target: u32, id: u32) {
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if id != 0 && !self.buffers.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        match target {
            constants::ARRAY_BUFFER => self.bound_array_buffer = id,
            constants::ELEMENT_ARRAY_BUFFER => {
                if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                    vao.element_buffer = id;
                }
            }
            constants::UNIFORM_BUFFER => self.bound_uniform_buffer = id,
            constants::COPY_READ_BUFFER => self.bound_copy_read_buffer = id,
            constants::COPY_WRITE_BUFFER => self.bound_copy_write_buffer = id,
            constants::PIXEL_PACK_BUFFER => self.bound_pixel_pack_buffer = id,
            constants::PIXEL_UNPACK_BUFFER => self.bound_pixel_unpack_buffer = id,
            constants::TRANSFORM_FEEDBACK_BUFFER => self.bound_transform_feedback_buffer = id,
            _ => {}
        }
    }

    fn reserve_buffer_growth(&mut self, id: u32, new_len: usize) -> bool {
        let (old, target) = self.buffers.get(&id).map_or((0, new_len), |b| {
            let cap = b.data.capacity();
            (cap, buffer_target_capacity(cap, new_len))
        });
        let used = self.memory_used_bytes();
        let projected = used.saturating_sub(old).saturating_add(target);
        if projected > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        true
    }

    #[inline(never)]
    pub fn buffer_data(&mut self, target: u32, data: &[u8]) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if !self.reserve_buffer_growth(id, data.len()) {
            return;
        }
        let old = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        let target_cap = buffer_target_capacity(old, data.len());
        if let Some(buffer) = self.buffers.get_mut(&id) {
            if buffer.data.capacity() != target_cap {
                buffer.data = Vec::with_capacity(target_cap);
            } else {
                buffer.data.clear();
            }
            buffer.data.extend_from_slice(data);
        }
        let new = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        self.adjust_memory(old, new);
        self.bump_buffer_version(id);
        self.note_buffer_mutation(id, target);
    }

    #[inline(never)]
    pub fn buffer_data_zeroed(&mut self, target: u32, size: usize) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if !self.reserve_buffer_growth(id, size) {
            return;
        }
        let old = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        let target_cap = buffer_target_capacity(old, size);
        if let Some(buffer) = self.buffers.get_mut(&id) {
            if buffer.data.capacity() != target_cap {
                buffer.data = Vec::with_capacity(target_cap);
            } else {
                buffer.data.clear();
            }
            buffer.data.resize(size, 0);
        }
        let new = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        self.adjust_memory(old, new);
        self.bump_buffer_version(id);
        self.note_buffer_mutation(id, target);
    }

    #[inline(never)]
    pub fn buffer_sub_data(&mut self, target: u32, offset: usize, data: &[u8]) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some(buffer) = self.buffers.get_mut(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let end = offset.saturating_add(data.len());
        if end > buffer.data.len() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        buffer.data[offset..end].copy_from_slice(data);
        self.bump_buffer_version(id);
        self.note_buffer_mutation(id, target);
    }

    /// `glGetBufferSubData`: copies a byte range of the bound buffer into `out`.
    pub fn get_buffer_sub_data(&mut self, target: u32, offset: usize, out: &mut [u8]) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some(buffer) = self.buffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let Some(end) = offset.checked_add(out.len()) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        if end > buffer.data.len() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        out.copy_from_slice(&buffer.data[offset..end]);
    }

    pub fn copy_buffer_sub_data(
        &mut self,
        read_target: u32,
        write_target: u32,
        read_offset: usize,
        write_offset: usize,
        size: usize,
    ) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(read_target) || !Self::is_buffer_target(write_target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let read_id = self.buffer_for_target(read_target);
        let write_id = self.buffer_for_target(write_target);
        if read_id == 0 || write_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some(read_end) = read_offset.checked_add(size) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let Some(write_end) = write_offset.checked_add(size) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let read_len = self.buffers.get(&read_id).map_or(0, |b| b.data.len());
        let write_len = self.buffers.get(&write_id).map_or(0, |b| b.data.len());
        if read_end > read_len || write_end > write_len {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if read_id == write_id {
            if let Some(buffer) = self.buffers.get_mut(&read_id) {
                buffer.data.copy_within(read_offset..read_end, write_offset);
            }
        } else {
            // Chunked so a large copy never allocates a second buffer-sized scratch.
            const CHUNK: usize = 64 * 1024;
            let mut scratch = [0u8; CHUNK];
            let mut copied = 0;
            while copied < size {
                let n = (size - copied).min(CHUNK);
                if let Some(buffer) = self.buffers.get(&read_id) {
                    scratch[..n]
                        .copy_from_slice(&buffer.data[read_offset + copied..read_offset + copied + n]);
                }
                if let Some(buffer) = self.buffers.get_mut(&write_id) {
                    buffer.data[write_offset + copied..write_offset + copied + n]
                        .copy_from_slice(&scratch[..n]);
                }
                copied += n;
            }
        }
        self.note_buffer_mutation(write_id, write_target);
        self.bump_buffer_version(write_id);
    }

    pub fn bind_buffer_base(&mut self, target: u32, index: u32, id: u32) {
        if target != constants::UNIFORM_BUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if index as usize >= MAX_UBO_BINDINGS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if id == 0 {
            self.ubo_bindings[index as usize] = None;
            self.bump_ubo_generation();
            return;
        }
        if !self.buffers.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Resolve the live buffer length at draw time so a later `bufferData` growth is seen.
        self.ubo_bindings[index as usize] = Some(UboBinding { id, offset: 0, size: None });
        self.bump_ubo_generation();
    }

    pub fn bind_buffer_range(
        &mut self,
        target: u32,
        index: u32,
        id: u32,
        offset: usize,
        size: usize,
    ) {
        if target != constants::UNIFORM_BUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if index as usize >= MAX_UBO_BINDINGS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if id == 0 {
            self.ubo_bindings[index as usize] = None;
            self.bump_ubo_generation();
            return;
        }
        let Some(buffer) = self.buffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        if size == 0 || offset.saturating_add(size) > buffer.data.len() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.ubo_bindings[index as usize] = Some(UboBinding { id, offset, size: Some(size) });
        self.bump_ubo_generation();
    }

    pub fn create_vertex_array(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<VertexArray>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.vaos.insert(id, VertexArray::default());
        id
    }

    pub fn delete_vertex_array(&mut self, id: u32) {
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.vaos.remove(&id).is_some() {
            self.adjust_memory(size_of::<VertexArray>(), 0);
        }
        if self.bound_vao == id {
            self.bound_vao = 0;
        }
    }

    pub fn bind_vertex_array(&mut self, id: u32) {
        if id != 0 && !self.vaos.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.bound_vao = id;
    }

    pub fn enable_vertex_attrib_array(&mut self, loc: u32) {
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => attrib.enabled = true,
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn disable_vertex_attrib_array(&mut self, loc: u32) {
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => attrib.enabled = false,
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    fn current_vao_attrib_mut(&mut self, loc: u32) -> Option<&mut VertexAttrib> {
        if loc as usize >= MAX_VERTEX_ATTRIBS {
            return None;
        }
        let vao = self.vaos.get_mut(&self.bound_vao)?;
        vao.layout_gen = vao.layout_gen.wrapping_add(1);
        Some(&mut vao.attribs[loc as usize])
    }

    pub fn vertex_attrib_pointer(
        &mut self,
        loc: u32,
        size: i32,
        ty: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
    ) {
        self.write_attrib_pointer(loc, size, ty, normalized, stride, offset, AttribPointer::Float);
    }

    pub fn vertex_attrib_i_pointer(
        &mut self,
        loc: u32,
        size: i32,
        ty: u32,
        stride: i32,
        offset: usize,
    ) {
        self.write_attrib_pointer(loc, size, ty, false, stride, offset, AttribPointer::Integer);
    }

    /// Shared body of `vertexAttribPointer` and `vertexAttribIPointer`.
    #[allow(clippy::too_many_arguments)]
    fn write_attrib_pointer(
        &mut self,
        loc: u32,
        size: i32,
        ty: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
        kind: AttribPointer,
    ) {
        if !(1..=4).contains(&size) || stride < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if type_size(ty).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let buffer = self.bound_array_buffer;
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => {
                *attrib = VertexAttrib {
                    enabled: attrib.enabled,
                    size,
                    ty,
                    normalized,
                    stride,
                    offset,
                    divisor: attrib.divisor,
                    buffer,
                    integer: kind == AttribPointer::Integer,
                    generic: attrib.generic,
                };
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn vertex_attrib_divisor(&mut self, loc: u32, divisor: u32) {
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => attrib.divisor = divisor,
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn vertex_attrib_4f(&mut self, loc: u32, x: f32, y: f32, z: f32, w: f32) {
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => attrib.generic = [x, y, z, w],
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    /// `glVertexAttribI4i`: the integer generic value is stored as its exact `f32` value.
    pub fn vertex_attrib_i4i(&mut self, loc: u32, x: i32, y: i32, z: i32, w: i32) {
        self.vertex_attrib_4f(loc, x as f32, y as f32, z as f32, w as f32);
    }

    /// `glVertexAttribI4ui`: the unsigned generic value is stored as its exact `f32` value.
    pub fn vertex_attrib_i4ui(&mut self, loc: u32, x: u32, y: u32, z: u32, w: u32) {
        self.vertex_attrib_4f(loc, x as f32, y as f32, z as f32, w as f32);
    }

    fn stage_of(gl_stage: u32) -> Option<ShaderStage> {
        match gl_stage {
            constants::VERTEX_SHADER => Some(ShaderStage::Vertex),
            constants::FRAGMENT_SHADER => Some(ShaderStage::Fragment),
            _ => None,
        }
    }

    pub fn create_shader(&mut self, stage_gl: u32) -> u32 {
        if Self::stage_of(stage_gl).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return 0;
        }
        if self.object_limit_reached() || !self.reserve_entry(size_of::<ShaderObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.shaders.insert(
            id,
            ShaderObject {
                stage: stage_gl,
                source: PackedSource::Raw(Box::default()),
                compiled: false,
                log: String::new(),
                raw: None,
                deleted: false,
                attach_count: 0,
            },
        );
        id
    }

    /// Flags a shader for deletion; it is reaped now when no program still attaches it.
    pub fn delete_shader(&mut self, id: u32) {
        let Some(shader) = self.shaders.get(&id) else { return };
        if shader.attach_count > 0 {
            if let Some(shader) = self.shaders.get_mut(&id) {
                shader.deleted = true;
            }
            return;
        }
        let removed = self.shaders.remove(&id).map_or(0, |s| shader_bytes(&s));
        self.adjust_memory(removed, 0);
    }

    /// Drops one attachment from `shader`, reaping it when it was already deleted.
    fn release_attachment(&mut self, shader: u32) {
        let Some(entry) = self.shaders.get_mut(&shader) else { return };
        entry.attach_count = entry.attach_count.saturating_sub(1);
        if entry.attach_count > 0 || !entry.deleted {
            return;
        }
        let removed = self.shaders.remove(&shader).map_or(0, |s| shader_bytes(&s));
        self.adjust_memory(removed, 0);
    }

    pub fn shader_source(&mut self, id: u32, src: &str) {
        if src.len() > MAX_SHADER_SOURCE_BYTES {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let old = match self.shaders.get(&id) {
            Some(shader) => shader.source.heap_bytes(),
            None => {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
        };
        let packed = PackedSource::pack(src);
        let new = packed.heap_bytes();
        let used = self.memory_used_bytes();
        if used.saturating_sub(old).saturating_add(new) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        if let Some(shader) = self.shaders.get_mut(&id) {
            shader.source = packed;
        }
        self.adjust_memory(old, new);
    }

    /// Returns the source text this shader was given, unpacked byte for byte.
    pub fn get_shader_source(&self, id: u32) -> Option<String> {
        self.shaders.get(&id).map(|shader| shader.source.unpack())
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn compile_shader(&mut self, id: u32) -> bool {
        let Some(shader) = self.shaders.get(&id) else {
            self.set_error(constants::INVALID_VALUE);
            return false;
        };
        let old = shader_bytes(shader);
        let source_bytes = shader.source.heap_bytes();
        let source = shader.source.unpack();
        let api = self.api;
        let stage = Self::stage_of(shader.stage);
        let compiled = stage.map(|stage| glsl::compile_stage(&source, stage, api));

        let mut log = String::new();
        let mut raw = None;
        let mut ok = false;
        match compiled {
            None => log = "invalid shader stage".to_string(),
            Some(Ok(shader_ir)) => {
                raw = Some(Box::new(shader_ir));
                ok = true;
            }
            Some(Err(message)) => log = truncate_info_log(message),
        }
        // Admit the packed source, the retained log and the raw IR together, before storing it.
        let raw_bytes = raw.as_deref().map_or(0, raw_shader_bytes);
        let projected = size_of::<ShaderObject>()
            .saturating_add(source_bytes)
            .saturating_add(log.len())
            .saturating_add(raw_bytes);
        if self.memory_used_bytes().saturating_sub(old).saturating_add(projected)
            > self.max_memory_bytes
        {
            // Refuse the compile and drop the unpriced log so the counter never passes the cap.
            self.set_error(constants::OUT_OF_MEMORY);
            let refused_ir = raw.is_some();
            raw = None;
            ok = false;
            log = String::new();
            // Keep the reason only for a refused IR, and only when the reason itself fits.
            let short = size_of::<ShaderObject>()
                .saturating_add(source_bytes)
                .saturating_add(SHADER_OOM_LOG.len());
            if refused_ir
                && self.memory_used_bytes().saturating_sub(old).saturating_add(short)
                    <= self.max_memory_bytes
            {
                log = SHADER_OOM_LOG.to_string();
            }
        }
        if let Some(shader) = self.shaders.get_mut(&id) {
            shader.compiled = ok;
            shader.raw = raw;
            shader.log = log;
        }
        let new = self.shaders.get(&id).map_or(0, shader_bytes);
        self.adjust_memory(old, new);
        ok
    }

    pub fn get_shader_info_log(&self, id: u32) -> &str {
        self.shaders.get(&id).map_or("", |s| s.log.as_str())
    }

    pub fn get_shader_compiled(&self, id: u32) -> bool {
        self.shaders.get(&id).is_some_and(|s| s.compiled)
    }

    /// `glGetShaderParameter`: SHADER_TYPE, COMPILE_STATUS, and DELETE_STATUS.
    pub fn get_shader_parameter(&self, id: u32, pname: u32) -> Option<i32> {
        let shader = self.shaders.get(&id)?;
        match pname {
            constants::SHADER_TYPE => Some(shader.stage as i32),
            constants::COMPILE_STATUS => Some(i32::from(shader.compiled)),
            constants::DELETE_STATUS => Some(i32::from(shader.deleted)),
            _ => None,
        }
    }

    pub fn create_program(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(program_object_bytes()) {
            return 0;
        }
        let id = self.alloc_id();
        self.programs.insert(id, Box::new(ProgramObject::new()));
        id
    }

    /// A deleted program stays installed while it is current, so draws and uniforms still work.
    #[inline(never)]
    pub fn delete_program(&mut self, id: u32) {
        self.clip_cache.clear();
        if self.current_program == Some(id) {
            if let Some(program) = self.programs.get_mut(&id) {
                program.deleted = true;
            }
            return;
        }
        self.reap_program(id);
    }

    /// Drops one program that is not current, releasing its bytes and its shader references.
    fn reap_program(&mut self, id: u32) {
        let Some(program) = self.programs.remove(&id) else { return };
        let removed = program_bytes(&program);
        let attached = program.attached;
        self.adjust_memory(removed, 0);
        if self.current_program == Some(id) {
            self.current_program = None;
        }
        if self.last_vs_draw.0 == id {
            self.last_vs_draw = (0, 0);
        }
        // Deleting the last program that attaches a deleted shader reaps that shader.
        for shader in attached {
            self.release_attachment(shader);
        }
    }

    pub fn attach_shader(&mut self, prog: u32, shader: u32) {
        if !self.shaders.contains_key(&shader) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        match self.programs.get_mut(&prog) {
            Some(program) => {
                if !program.attached.contains(&shader) {
                    program.attached.push(shader);
                    self.memory_bytes = self.memory_bytes.saturating_add(size_of::<u32>());
                    if let Some(entry) = self.shaders.get_mut(&shader) {
                        entry.attach_count = entry.attach_count.saturating_add(1);
                    }
                }
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn detach_shader(&mut self, prog: u32, shader: u32) {
        match self.programs.get_mut(&prog) {
            Some(program) => {
                let before = program.attached.len();
                program.attached.retain(|s| *s != shader);
                let dropped = before - program.attached.len();
                if dropped == 0 {
                    return;
                }
                self.memory_bytes =
                    self.memory_bytes.saturating_sub(dropped * size_of::<u32>());
                self.release_attachment(shader);
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn bind_attrib_location(&mut self, prog: u32, index: u32, name: &str) {
        if index as usize >= MAX_VERTEX_ATTRIBS || name.len() > MAX_PROGRAM_IDENTIFIER_BYTES {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        match self.programs.get(&prog) {
            Some(program) => {
                let before = program
                    .bound_attribs
                    .iter()
                    .filter(|(n, _)| n == name)
                    .map(|(n, _)| n.len() + size_of::<u32>())
                    .sum::<usize>();
                let after = name.len() + size_of::<u32>();
                // Price the replacement before mutating, so a refused bind keeps the counter.
                if self.memory_bytes.saturating_sub(before).saturating_add(after)
                    > self.max_memory_bytes
                {
                    self.set_error(constants::OUT_OF_MEMORY);
                    return;
                }
                if let Some(program) = self.programs.get_mut(&prog) {
                    program.bound_attribs.retain(|(n, _)| n != name);
                    program.bound_attribs.push((name.to_string(), index));
                }
                self.adjust_memory(before, after);
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    fn fail_link(&mut self, prog: u32, message: String) -> bool {
        let message = truncate_info_log(message);
        let old = self.programs.get(&prog).map_or(0, |program| program_bytes(program));
        if let Some(program) = self.programs.get_mut(&prog) {
            program.linked = false;
            program.compiled = None;
            program.fast_kernel = None;
            program.vs_fast = None;
            program.ubo_sync_generation = 0;
            program.fs_branch_slots = Box::new([]);
            program.fs_spec_source = None;
            program.fs_spec_cache.clear();
            program.log = String::new();
        }
        // Price the log against the failure state: a message that does not fit is dropped.
        let base = self.programs.get(&prog).map_or(0, |program| program_bytes(program));
        let fits = self
            .memory_used_bytes()
            .saturating_sub(old)
            .saturating_add(base)
            .saturating_add(message.len())
            <= self.max_memory_bytes;
        if let Some(program) = self.programs.get_mut(&prog) {
            program.log = if fits { message } else { String::new() };
        }
        let new = self.programs.get(&prog).map_or(0, |program| program_bytes(program));
        self.adjust_memory(old, new);
        false
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn link_program(&mut self, prog: u32) -> bool {
        let Some(program) = self.programs.get(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return false;
        };
        let attached = program.attached.clone();
        let bound = program.bound_attribs.clone();
        let api = self.api;
        // Linking consumes the raw IR, so a linked program never keeps a second copy of it.
        let shader_bytes_before = self.attached_shader_bytes(&attached);
        let (vs, fs, over_budget) = take_stage_raws(
            &mut self.shaders,
            &attached,
            api,
            self.memory_bytes,
            self.max_memory_bytes,
        );
        // The taken IR is gone even when the link fails, so reprice the shaders before returning.
        let shader_bytes_after = self.attached_shader_bytes(&attached);
        self.adjust_memory(shader_bytes_before, shader_bytes_after);
        if over_budget {
            self.set_error(constants::OUT_OF_MEMORY);
            return self.fail_link(prog, PROGRAM_OOM_LOG.to_string());
        }
        let (Some(vs), Some(fs)) = (vs, fs) else {
            return self.fail_link(
                prog,
                "program needs one compiled vertex and one compiled fragment shader".to_string(),
            );
        };
        let stages = match build_linked_stages(vs, fs, &bound) {
            Ok(stages) => stages,
            Err(message) => return self.fail_link(prog, message),
        };
        match build_and_commit_program(
            &mut self.programs,
            prog,
            attached,
            bound,
            stages,
            self.memory_bytes,
            self.max_memory_bytes,
        ) {
            Ok((old_total, actual)) => {
                self.adjust_memory(old_total, actual);
                self.program_link_gen = self.program_link_gen.wrapping_add(1).max(1);
                self.clip_cache.clear();
                true
            }
            Err(message) => {
                self.set_error(constants::OUT_OF_MEMORY);
                self.fail_link(prog, message)
            }
        }
    }

    /// Retained bytes of the shaders in one attachment list, for re-pricing after a link.
    fn attached_shader_bytes(&self, attached: &[u32]) -> usize {
        attached.iter().filter_map(|id| self.shaders.get(id)).map(shader_bytes).sum()
    }

    pub fn get_program_info_log(&self, prog: u32) -> &str {
        self.programs.get(&prog).map_or("", |p| p.log.as_str())
    }

    pub fn get_program_linked(&self, prog: u32) -> bool {
        self.programs.get(&prog).is_some_and(|p| p.linked)
    }

    /// `glGetProgramParameter`: status flags, attached shader count, and active counts.
    pub fn get_program_parameter(&self, prog: u32, pname: u32) -> Option<i32> {
        let program = self.programs.get(&prog)?;
        match pname {
            constants::LINK_STATUS | constants::VALIDATE_STATUS => Some(i32::from(program.linked)),
            constants::DELETE_STATUS => Some(i32::from(program.deleted)),
            constants::ATTACHED_SHADERS => Some(program.attached.len() as i32),
            constants::ACTIVE_UNIFORMS => Some(self.get_active_uniforms(prog).len() as i32),
            constants::ACTIVE_ATTRIBUTES => Some(self.get_active_attribs(prog).len() as i32),
            _ => None,
        }
    }

    pub fn use_program(&mut self, prog: u32) {
        let previous = self.current_program;
        if prog == 0 {
            self.current_program = None;
            if let Some(old) = previous {
                self.reap_if_deleted(old);
            }
            return;
        }
        match self.programs.get(&prog) {
            // A deleted program stays usable while it is current, but no longer accepts a bind.
            Some(program) if program.deleted && previous != Some(prog) => {
                self.set_error(constants::INVALID_OPERATION);
            }
            Some(program) if program.linked => {
                self.current_program = Some(prog);
                if let Some(old) = previous.filter(|old| *old != prog) {
                    self.reap_if_deleted(old);
                }
            }
            Some(_) => self.set_error(constants::INVALID_OPERATION),
            None => self.set_error(constants::INVALID_OPERATION),
        }
    }

    /// Reaps a program that was deleted while current, now that the binding moved off it.
    fn reap_if_deleted(&mut self, id: u32) {
        if self.programs.get(&id).is_some_and(|program| program.deleted) {
            self.reap_program(id);
        }
    }

    pub fn get_attrib_location(&self, prog: u32, name: &str) -> i32 {
        let Some(compiled) = self.programs.get(&prog).and_then(|p| p.compiled.as_ref()) else {
            return -1;
        };
        compiled.attributes.iter().find(|a| a.name == name).map_or(-1, |a| a.location as i32)
    }

    pub fn get_uniform_location(&self, prog: u32, name: &str) -> i32 {
        let Some(program) = self.programs.get(&prog) else { return -1 };
        program.slab.location(name)
    }

    pub fn get_uniform_block_index(&self, prog: u32, name: &str) -> u32 {
        let Some(program) = self.programs.get(&prog) else {
            return constants::INVALID_INDEX;
        };
        program.slab.block_index(name)
    }

    pub fn uniform_block_binding(&mut self, prog: u32, block_index: u32, binding_point: u32) {
        if binding_point as usize >= MAX_UBO_BINDINGS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(program) = self.programs.get_mut(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        match program.block_bindings.get_mut(block_index as usize) {
            Some(slot) => {
                *slot = binding_point;
                self.bump_ubo_generation();
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn get_active_attribs(&self, prog: u32) -> Vec<(String, u32, u32)> {
        let Some(compiled) = self.programs.get(&prog).and_then(|p| p.compiled.as_ref()) else {
            return Vec::new();
        };
        compiled
            .attributes
            .iter()
            .map(|a| (a.name.clone(), 1, a.ty.gl_enum()))
            .collect()
    }

    pub fn get_active_uniforms(&self, prog: u32) -> Vec<(String, u32, u32)> {
        let Some(compiled) = self.programs.get(&prog).and_then(|p| p.compiled.as_ref()) else {
            return Vec::new();
        };
        compiled
            .uniforms
            .iter()
            .map(|u| {
                // WebGL reports every array, including a length-1 one, as `name[0]`.
                let name = if u.is_array || u.array_len > 1 {
                    format!("{}[0]", u.name)
                } else {
                    u.name.clone()
                };
                (name, u.array_len.max(1), u.ty.gl_enum())
            })
            .collect()
    }

    /// `glGetActiveUniformBlockName`: the name of block `index`, or `None` on an error.
    pub fn get_active_uniform_block_name(&mut self, prog: u32, index: u32) -> Option<String> {
        let Some(program) = self.programs.get(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        if !program.linked {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let name = program.slab.block_name(index).map(str::to_string);
        if name.is_none() {
            self.set_error(constants::INVALID_VALUE);
        }
        name
    }

    /// `glGetVertexAttrib*`: one property of attribute `index` in the bound vertex array.
    pub fn get_vertex_attrib(&mut self, index: u32, pname: u32) -> Option<ParameterValue> {
        if index as usize >= MAX_VERTEX_ATTRIBS {
            self.set_error(constants::INVALID_VALUE);
            return None;
        }
        let attrib = self
            .vaos
            .get(&self.bound_vao)
            .map_or(VertexAttrib::default(), |vao| vao.attribs[index as usize]);
        Some(match pname {
            constants::VERTEX_ATTRIB_ARRAY_ENABLED => ParameterValue::Bool(attrib.enabled),
            constants::VERTEX_ATTRIB_ARRAY_SIZE => ParameterValue::Int(attrib.size),
            constants::VERTEX_ATTRIB_ARRAY_STRIDE => ParameterValue::Int(attrib.stride),
            constants::VERTEX_ATTRIB_ARRAY_TYPE => ParameterValue::Int(attrib.ty as i32),
            constants::VERTEX_ATTRIB_ARRAY_NORMALIZED => ParameterValue::Bool(attrib.normalized),
            constants::VERTEX_ATTRIB_ARRAY_INTEGER => ParameterValue::Bool(attrib.integer),
            constants::VERTEX_ATTRIB_ARRAY_DIVISOR => ParameterValue::Int(attrib.divisor as i32),
            constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING => {
                ParameterValue::Int(attrib.buffer as i32)
            }
            constants::CURRENT_VERTEX_ATTRIB => ParameterValue::Floats(attrib.generic.to_vec()),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return None;
            }
        })
    }

    /// `glGetVertexAttribOffset`: the byte offset of attribute `index`'s data, or `0`.
    pub fn get_vertex_attrib_offset(&mut self, index: u32, pname: u32) -> u32 {
        if index as usize >= MAX_VERTEX_ATTRIBS {
            self.set_error(constants::INVALID_VALUE);
            return 0;
        }
        if pname != constants::VERTEX_ATTRIB_ARRAY_POINTER {
            self.set_error(constants::INVALID_ENUM);
            return 0;
        }
        self.vaos
            .get(&self.bound_vao)
            .map_or(0, |vao| vao.attribs[index as usize].offset as u32)
    }

    /// `glGetUniform*`: the current value of one linked uniform location.
    pub fn get_uniform(&self, prog: u32, location: i32) -> Option<ParameterValue> {
        if location < 0 {
            return None;
        }
        let program = self.programs.get(&prog)?;
        let entry = program.locations.get(location as usize)?;
        if entry.is_sampler {
            // A sampler in both stages keeps one unit per stage; either reports the same.
            let unit = entry
                .fs_sampler_slot
                .and_then(|slot| program.fs_sampler_units.get(slot as usize).copied())
                .or_else(|| {
                    entry
                        .vs_sampler_slot
                        .and_then(|slot| program.vs_sampler_units.get(slot as usize).copied())
                })
                .unwrap_or(0);
            return Some(ParameterValue::Int(unit as i32));
        }
        let (offset, source) = match (entry.fs_offset, entry.vs_offset) {
            (Some(offset), _) => (offset as usize, &program.fs_uniforms),
            (None, Some(offset)) => (offset as usize, &program.vs_uniforms),
            (None, None) => return None,
        };
        let count = entry.ty.scalar_count();
        let values = source.get(offset..offset.checked_add(count)?)?;
        if entry.is_bool {
            return Some(if count == 1 {
                ParameterValue::Bool(values[0] != 0.0)
            } else {
                ParameterValue::BoolArray(values.iter().map(|&value| value != 0.0).collect())
            });
        }
        if is_integer_type(entry.ty) {
            return Some(if count == 1 {
                ParameterValue::Int(values[0] as i32)
            } else {
                ParameterValue::Ints(values.iter().map(|&value| value as i32).collect())
            });
        }
        Some(if count == 1 {
            ParameterValue::Float(values[0])
        } else {
            ParameterValue::Floats(values.to_vec())
        })
    }

    fn write_uniform_f32(&mut self, location: i32, values: &[f32]) {
        if location < 0 {
            return;
        }
        let Some(pid) = self.current_program else { return };
        let Some(program) = self.programs.get_mut(&pid) else { return };
        let Some(entry) = program.locations.get(location as usize) else { return };
        let vs_offset = entry.vs_offset;
        let fs_offset = entry.fs_offset;
        let remaining = entry.remaining;
        let is_sampler = entry.is_sampler;
        let is_bool = entry.is_bool;
        if is_sampler {
            return;
        }
        let count = values.len().min(remaining);
        let mut changed = false;
        for (i, &value) in values.iter().take(count).enumerate() {
            let value = if is_bool { bool_lane(value) } else { value };
            if let Some(off) = vs_offset {
                if let Some(slot) = program.vs_uniforms.get_mut(off as usize + i) {
                    if *slot != value {
                        *slot = value;
                        changed = true;
                    }
                }
            }
            if let Some(off) = fs_offset {
                if let Some(slot) = program.fs_uniforms.get_mut(off as usize + i) {
                    if *slot != value {
                        *slot = value;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            program.uniform_gen = program.uniform_gen.wrapping_add(1);
        }
    }

    fn write_uniform_i32(&mut self, location: i32, values: &[i32]) {
        if location < 0 {
            return;
        }
        let Some(pid) = self.current_program else { return };
        let sampler = {
            let Some(program) = self.programs.get(&pid) else { return };
            let Some(entry) = program.locations.get(location as usize) else { return };
            if entry.is_sampler {
                Some((entry.vs_sampler_slot, entry.fs_sampler_slot, entry.remaining))
            } else {
                None
            }
        };
        if let Some((vs_slot, fs_slot, remaining)) = sampler {
            let Some(program) = self.programs.get_mut(&pid) else { return };
            for (i, &value) in values.iter().take(remaining).enumerate() {
                let unit = u32::try_from(value).unwrap_or(0);
                // A sampler declared in both stages owns one slot per stage, so both update.
                if let Some(slot) = vs_slot {
                    if let Some(entry) = program.vs_sampler_units.get_mut(slot as usize + i) {
                        *entry = unit;
                    }
                }
                if let Some(slot) = fs_slot {
                    if let Some(entry) = program.fs_sampler_units.get_mut(slot as usize + i) {
                        *entry = unit;
                    }
                }
            }
            return;
        }
        if values.len() <= 16 {
            let mut floats = [0.0f32; 16];
            for (slot, &value) in floats.iter_mut().zip(values) {
                *slot = value as f32;
            }
            self.write_uniform_f32(location, &floats[..values.len()]);
            return;
        }
        let floats: Vec<f32> = values.iter().map(|&v| v as f32).collect();
        self.write_uniform_f32(location, &floats);
    }

    fn write_uniform_matrix(&mut self, location: i32, transpose: bool, values: &[f32], dim: usize) {
        if !transpose {
            self.write_uniform_f32(location, values);
            return;
        }
        let block = dim * dim;
        let mut scratch = core::mem::take(&mut self.uniform_scratch);
        scratch.clear();
        scratch.extend_from_slice(values);
        for chunk in scratch.chunks_exact_mut(block) {
            for row in 0..dim {
                for col in row + 1..dim {
                    chunk.swap(row * dim + col, col * dim + row);
                }
            }
        }
        self.write_uniform_f32(location, &scratch);
        self.uniform_scratch = scratch;
    }

    pub fn uniform1f(&mut self, location: i32, x: f32) {
        self.write_uniform_f32(location, &[x]);
    }

    pub fn uniform2f(&mut self, location: i32, x: f32, y: f32) {
        self.write_uniform_f32(location, &[x, y]);
    }

    pub fn uniform3f(&mut self, location: i32, x: f32, y: f32, z: f32) {
        self.write_uniform_f32(location, &[x, y, z]);
    }

    pub fn uniform4f(&mut self, location: i32, x: f32, y: f32, z: f32, w: f32) {
        self.write_uniform_f32(location, &[x, y, z, w]);
    }

    pub fn uniform1i(&mut self, location: i32, x: i32) {
        self.write_uniform_i32(location, &[x]);
    }

    pub fn uniform2i(&mut self, location: i32, x: i32, y: i32) {
        self.write_uniform_i32(location, &[x, y]);
    }

    pub fn uniform3i(&mut self, location: i32, x: i32, y: i32, z: i32) {
        self.write_uniform_i32(location, &[x, y, z]);
    }

    pub fn uniform4i(&mut self, location: i32, x: i32, y: i32, z: i32, w: i32) {
        self.write_uniform_i32(location, &[x, y, z, w]);
    }

    pub fn uniform1fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, v);
    }

    pub fn uniform2fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, v);
    }

    pub fn uniform3fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, v);
    }

    pub fn uniform4fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, v);
    }

    pub fn uniform1iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, v);
    }

    pub fn uniform2iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, v);
    }

    pub fn uniform3iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, v);
    }

    pub fn uniform4iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, v);
    }

    pub fn uniform_matrix2fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix(location, transpose, v, 2);
    }

    pub fn uniform_matrix3fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix(location, transpose, v, 3);
    }

    pub fn uniform_matrix4fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix(location, transpose, v, 4);
    }

    /// Non-square matrices have no transpose form in WebGL 2.
    fn write_uniform_matrix_rect(&mut self, location: i32, transpose: bool, v: &[f32]) {
        if transpose {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.write_uniform_f32(location, v);
    }

    pub fn uniform_matrix_2x3fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v);
    }

    pub fn uniform_matrix_3x2fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v);
    }

    pub fn uniform_matrix_2x4fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v);
    }

    pub fn uniform_matrix_4x2fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v);
    }

    pub fn uniform_matrix_3x4fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v);
    }

    pub fn uniform_matrix_4x3fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v);
    }

    pub fn uniform_1uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, v);
    }

    pub fn uniform_2uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, v);
    }

    pub fn uniform_3uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, v);
    }

    pub fn uniform_4uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, v);
    }

    /// Unsigned integer uniforms share the integer register layout; the bit pattern is kept.
    fn write_uniform_u32(&mut self, location: i32, values: &[u32]) {
        if values.len() <= 16 {
            let mut ints = [0i32; 16];
            for (slot, &value) in ints.iter_mut().zip(values) {
                *slot = value as i32;
            }
            self.write_uniform_i32(location, &ints[..values.len()]);
            return;
        }
        let ints: Vec<i32> = values.iter().map(|&v| v as i32).collect();
        self.write_uniform_i32(location, &ints);
    }

    fn active_unit_index(&self) -> usize {
        (self.active_texture.saturating_sub(constants::TEXTURE0) as usize).min(MAX_SAMPLERS - 1)
    }

    fn bound_texture_id(&self) -> u32 {
        self.bound_texture_for(constants::TEXTURE_2D)
    }

    /// Texture bound to `target_gl` on the active unit; array and 3D targets keep own slots.
    fn bound_texture_for(&self, target_gl: u32) -> u32 {
        let unit = self.active_unit_index();
        match target_gl {
            constants::TEXTURE_2D_ARRAY => self.bound_textures_array[unit],
            constants::TEXTURE_3D => self.bound_textures_3d[unit],
            _ => self.bound_textures[unit],
        }
    }

    /// Binding a draw's sampler target selects; cube shares the 2D slot per unit.
    fn sampler_binding(&self, target: TextureTarget, unit: usize) -> u32 {
        match target {
            TextureTarget::Tex2DArray => self.bound_textures_array[unit],
            TextureTarget::Tex3D => self.bound_textures_3d[unit],
            TextureTarget::Tex2D | TextureTarget::CubeMap => self.bound_textures[unit],
        }
    }

    /// Texture bound to `target` on the active unit, or `0` when the slot holds another kind.
    fn texture_binding(&self, target: TextureTarget) -> u32 {
        let id = self.sampler_binding(target, self.active_unit_index());
        if id != 0 && self.textures.get(&id).is_some_and(|t| t.target == target) {
            id
        } else {
            0
        }
    }

    /// True for the four texture targets WebGL 2 binds with `glBindTexture`.
    fn is_texture_target(target_gl: u32) -> bool {
        matches!(
            target_gl,
            constants::TEXTURE_2D
                | constants::TEXTURE_CUBE_MAP
                | constants::TEXTURE_2D_ARRAY
                | constants::TEXTURE_3D
        )
    }

    pub fn create_texture(&mut self) -> u32 {
        let bytes = size_of::<Texture>() + TEXTURE_ZERO_ENTRY_BYTES;
        if self.object_limit_reached() || !self.reserve_entry(bytes) {
            return 0;
        }
        let id = self.alloc_id();
        self.textures.insert(id, Texture::new(TextureTarget::Tex2D));
        self.texture_zero_levels.insert(id, 0);
        id
    }

    pub fn delete_texture(&mut self, id: u32) {
        // Flush dirty FBO planes into the texture before it disappears.
        let affected: Vec<u32> = self
            .framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_texture(*fbo_id, id))
            .collect();
        for &fbo_id in &affected {
            self.sync_framebuffer(fbo_id);
        }
        let removed = self.textures.remove(&id).map_or(0, |t| texture_bytes(&t));
        let zero_entry = if self.texture_zero_levels.remove(&id).is_some() {
            TEXTURE_ZERO_ENTRY_BYTES
        } else {
            0
        };
        self.adjust_memory(removed.saturating_add(zero_entry), 0);
        for slot in &mut self.bound_textures {
            if *slot == id {
                *slot = 0;
            }
        }
        for slot in &mut self.bound_textures_array {
            if *slot == id {
                *slot = 0;
            }
        }
        for slot in &mut self.bound_textures_3d {
            if *slot == id {
                *slot = 0;
            }
        }
        for fbo in self.framebuffers.values_mut() {
            for att in &mut fbo.colors {
                if matches!(att, Some(Attachment::Texture { id: t, .. }) if *t == id) {
                    *att = None;
                }
            }
            if matches!(fbo.depth, Some(Attachment::Texture { id: t, .. }) if t == id) {
                fbo.depth = None;
            }
            if matches!(fbo.stencil, Some(Attachment::Texture { id: t, .. }) if t == id) {
                fbo.stencil = None;
            }
        }
        for fbo_id in affected {
            self.refresh_after_attachment_change(fbo_id);
        }
    }

    pub fn active_texture(&mut self, unit_gl: u32) {
        if !(constants::TEXTURE0..constants::TEXTURE0 + MAX_SAMPLERS as u32).contains(&unit_gl) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        self.active_texture = unit_gl;
    }

    pub fn bind_texture(&mut self, target_gl: u32, id: u32) {
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if id != 0 && !self.textures.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let unit = self.active_unit_index();
        match target_gl {
            constants::TEXTURE_2D_ARRAY => self.bound_textures_array[unit] = id,
            constants::TEXTURE_3D => self.bound_textures_3d[unit] = id,
            _ => self.bound_textures[unit] = id,
        }
        if id != 0 {
            let expected = Self::texture_target_of(target_gl);
            if let Some(texture) = self.textures.get_mut(&id) {
                if texture.mip_count() == 0 {
                    texture.target = expected;
                }
            }
        }
    }

    /// `TextureTarget` a bind target selects.
    fn texture_target_of(target_gl: u32) -> TextureTarget {
        match target_gl {
            constants::TEXTURE_CUBE_MAP => TextureTarget::CubeMap,
            constants::TEXTURE_2D_ARRAY => TextureTarget::Tex2DArray,
            constants::TEXTURE_3D => TextureTarget::Tex3D,
            _ => TextureTarget::Tex2D,
        }
    }

    pub fn tex_parameteri(&mut self, target_gl: u32, pname: u32, param: i32) {
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        // `TEXTURE_WRAP_R` only exists on the volumetric and array targets.
        if pname == constants::TEXTURE_WRAP_R
            && !matches!(target_gl, constants::TEXTURE_3D | constants::TEXTURE_2D_ARRAY)
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let result = {
            let Some(tex) = self.textures.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            apply_sampler_param(&mut tex.sampler, pname, param)
        };
        if let Err(code) = result {
            self.set_error(code);
        }
    }

    /// `glTexParameterf`; float LOD and anisotropy parameters keep their fractional value.
    pub fn tex_parameterf(&mut self, target_gl: u32, pname: u32, param: f32) {
        if matches!(
            pname,
            constants::TEXTURE_MIN_LOD
                | constants::TEXTURE_MAX_LOD
                | constants::TEXTURE_MAX_ANISOTROPY_EXT
        ) {
            if !Self::is_texture_target(target_gl) {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
            let id = self.bound_texture_for(target_gl);
            if id == 0 {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            let Some(tex) = self.textures.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            let result = match pname {
                constants::TEXTURE_MIN_LOD => {
                    tex.sampler.min_lod = param;
                    Ok(())
                }
                constants::TEXTURE_MAX_LOD => {
                    tex.sampler.max_lod = param;
                    Ok(())
                }
                _ => set_max_anisotropy(&mut tex.sampler, param),
            };
            if let Err(code) = result {
                self.set_error(code);
            }
            return;
        }
        self.tex_parameteri(target_gl, pname, param as i32);
    }

    pub fn pixel_storei(&mut self, pname: u32, param: i32) {
        match pname {
            constants::UNPACK_ALIGNMENT | constants::PACK_ALIGNMENT => {
                if !matches!(param, 1 | 2 | 4 | 8) {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if pname == constants::UNPACK_ALIGNMENT {
                    self.unpack.alignment = param as usize;
                } else {
                    self.pack_alignment = param as usize;
                }
            }
            constants::UNPACK_ROW_LENGTH => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.unpack.row_length = param as usize;
            }
            constants::UNPACK_SKIP_PIXELS => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.unpack.skip_pixels = param as usize;
            }
            constants::UNPACK_SKIP_ROWS => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.unpack.skip_rows = param as usize;
            }
            constants::UNPACK_IMAGE_HEIGHT => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.unpack.image_height = param as u32;
            }
            constants::UNPACK_SKIP_IMAGES => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.unpack.skip_images = param as u32;
            }
            constants::PACK_ROW_LENGTH => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.pack_row_length = param as usize;
            }
            constants::PACK_SKIP_PIXELS => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.pack_skip_pixels = param as usize;
            }
            constants::PACK_SKIP_ROWS => {
                if param < 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.pack_skip_rows = param as usize;
            }
            constants::UNPACK_FLIP_Y_WEBGL => self.unpack.flip_y = param != 0,
            constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL => {
                self.unpack.premultiply_alpha = param != 0;
            }
            constants::UNPACK_COLORSPACE_CONVERSION_WEBGL => {}
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    fn resolve_face(&self, target_gl: u32) -> Option<(usize, TextureTarget)> {
        match target_gl {
            constants::TEXTURE_2D => Some((0, TextureTarget::Tex2D)),
            constants::TEXTURE_CUBE_MAP_POSITIVE_X..=constants::TEXTURE_CUBE_MAP_NEGATIVE_Z => {
                let face = (target_gl - constants::TEXTURE_CUBE_MAP_POSITIVE_X) as usize;
                Some((face, TextureTarget::CubeMap))
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn tex_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some((face, expected)) = self.resolve_face(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let id = self.bound_texture_id();
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if tex.target != expected {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        // Flush pending draws into this texture before its level is replaced.
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let fmt = internal_tex_format(internal_fmt, format);
        let dtype = match TexDataType::from_gl(ty) {
            Some(dtype) => dtype,
            // Depth uploads allocate float storage; their texels arrive via `upload_depth_f32`.
            None if fmt.is_depth()
                && matches!(ty, constants::UNSIGNED_SHORT | constants::UNSIGNED_INT) =>
            {
                TexDataType::Float
            }
            None => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        // `balanced` trades a giant upload for a smaller one under pressure instead of
        // failing; the box-downsampled buffer replaces `data` and its dimensions.
        let downscaled = self.pressure_downscale(
            width as u32,
            height as u32,
            level,
            format,
            ty,
            fmt,
            dtype,
            data,
        );
        let (upload_w, upload_h, data) = match &downscaled {
            Some((dw, dh, bytes)) => (*dw, *dh, Some(bytes.as_slice())),
            None => (width as u32, height as u32, data),
        };
        // Pre-check the exact stored byte delta so an oversized upload never allocates. The
        // decoder packs narrow formats, so the budget charges the real packed size.
        let old = tex.level_bytes(face, level as usize);
        let old_total = tex.byte_size();
        let new = Texture::estimate_stored_bytes(upload_w, upload_h, 1, fmt, format, dtype);
        if !self.fits_after_eviction(old, new, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let unpack = self.unpack;
        // The client `format` owns the channel count, so a `RED` upload expands alpha to one.
        let uploaded = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            tex.upload_2d_src(
                face,
                level as usize,
                upload_w,
                upload_h,
                fmt,
                format,
                dtype,
                data,
                unpack,
            )
        };
        if let Err(code) = uploaded {
            self.set_error(code);
            return;
        }
        // Repack large opaque diffuse levels after the upload so the retained-byte delta
        // charges the 2 B/texel copy, not the pre-pack estimate.
        if self.quality.rgb565_diffuse {
            if let Some(tex) = self.textures.get_mut(&id) {
                tex.pack_rgb565_diffuse();
            }
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        if data.is_some() {
            self.set_texture_level_zero(id, level as usize, false);
        } else if expected == TextureTarget::Tex2D {
            self.set_texture_level_zero(id, level as usize, true);
        }
        // A redefined level replaces any attached FBO's shadow, so rebuild from the texture.
        self.refresh_framebuffers_using_texture_image(id, face, level as usize, usize::MAX);
    }

    /// Box-downsamples a large plain RGBA8 upload while texture memory is over
    /// `quality.pressure_downscale_bytes`, until `max(w, h) <= 512`. Returns the new
    /// dimensions and buffer, or `None` when no downscale is warranted.
    #[allow(clippy::too_many_arguments)]
    fn pressure_downscale(
        &self,
        width: u32,
        height: u32,
        level: i32,
        format: u32,
        ty: u32,
        fmt: TexFormat,
        dtype: TexDataType,
        data: Option<&[u8]>,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let limit = self.quality.pressure_downscale_bytes;
        if limit == 0 || level != 0 || (width <= 512 && height <= 512) {
            return None;
        }
        if format != constants::RGBA || ty != constants::UNSIGNED_BYTE {
            return None;
        }
        let unpack = self.unpack;
        if unpack.row_length != 0 || unpack.skip_pixels != 0 || unpack.skip_rows != 0 {
            return None;
        }
        let src = data?;
        let needed = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if width == 0 || height == 0 || src.len() < needed {
            return None;
        }
        let est = Texture::estimate_stored_bytes(width, height, 1, fmt, format, dtype);
        if self.memory_used_bytes().saturating_add(est) <= limit {
            return None;
        }
        Some(box_downsample_rgba(width, height, src))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: &[u8],
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || x < 0 || y < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some((face, expected)) = self.resolve_face(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let id = self.bound_texture_id();
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some(dtype) = TexDataType::from_gl(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let Some(target) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        if target.target != expected {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // The decoded sub-image is transient; charge the decoder's real 16 B/texel rate.
        let internal = target.level_format(face, level as usize).unwrap_or(TexFormat::Rgba8);
        let per_texel = Texture::storage_bytes_per_texel(internal, format, dtype);
        let transient = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(per_texel);
        if transient > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        // Flush dirty shadow planes first so the sub-image is not reverted by a later upload.
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        // A partial write expands a packed level to 4 B/texel RGBA, so refuse the promotion
        // before it allocates and charge the retained delta after it lands.
        let (old_total, extra) = {
            let Some(tex) = self.textures.get(&id) else { return };
            (tex.byte_size(), tex.level_writable_extra_bytes(face, level as usize))
        };
        if self.memory_bytes.saturating_add(extra) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let unpack = self.unpack;
        let written = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            // `sub_image_2d_src` fails only before its first write, so a rejected update leaves
            // the texture untouched and the old copy-then-swap rollback is unnecessary.
            tex.sub_image_2d_src(
                face,
                level as usize,
                x as u32,
                y as u32,
                width as u32,
                height as u32,
                format,
                dtype,
                data,
                unpack,
            )
        };
        if let Err(code) = written {
            self.set_error(code);
            return;
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level as usize, false);
        // Re-hydrate attached FBO shadows from the patched texture so a partial draw keeps it.
        self.refresh_framebuffers_using_texture_image(id, face, level as usize, usize::MAX);
    }

    pub fn tex_storage_2d(
        &mut self,
        target_gl: u32,
        levels: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
    ) {
        if self.lost() {
            return;
        }
        if levels <= 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let expected = match target_gl {
            constants::TEXTURE_2D => TextureTarget::Tex2D,
            constants::TEXTURE_CUBE_MAP => TextureTarget::CubeMap,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        // Validate the level count before any loop over it, so a huge value cannot spin.
        let (width, height) = (width as u32, height as u32);
        let max_levels = max_mip_levels(width.max(height));
        if levels as usize > MAX_TEXTURE_MIP_LEVELS || levels as usize > max_levels {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let id = self.bound_texture_id();
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if tex.target != expected {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        // Flush pending draws into this texture before its storage is reallocated.
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let fmt = internal_tex_format(internal_fmt, constants::RGBA);
        let faces = match expected {
            TextureTarget::CubeMap => 6usize,
            TextureTarget::Tex2D | TextureTarget::Tex2DArray | TextureTarget::Tex3D => 1usize,
        };
        // Sum the exact packed per-level allocation for every face before touching the texture.
        let mut new = 0usize;
        let (mut w, mut h) = (width, height);
        for _ in 0..levels {
            new = new.saturating_add(Texture::estimate_storage_level_bytes(w, h, 1, fmt));
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
        new = new.saturating_mul(faces);
        let old = tex.byte_size();
        if !self.fits_after_eviction(old, new, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let allocated = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            tex.allocate_storage_fmt(levels as u32, width, height, fmt)
        };
        if let Err(code) = allocated {
            self.set_error(code);
            return;
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old, new_total);
        self.set_texture_zero_levels(id, levels as usize, true);
        // Rebuild any FBO attached to the reallocated texture from its new levels.
        self.refresh_framebuffers_using_texture(id);
    }

    /// Bytes one volume of `width x height x depth` texels needs at `bytes_per_texel`.
    fn volume_bytes(width: u32, height: u32, depth: u32, bytes_per_texel: usize) -> usize {
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth as usize)
            .saturating_mul(bytes_per_texel)
    }

    /// Resolves a 3D/2D-array upload target and its bound texture, or sets the GL error.
    fn volume_target(&mut self, target_gl: u32) -> Option<u32> {
        let expected = match target_gl {
            constants::TEXTURE_3D => TextureTarget::Tex3D,
            constants::TEXTURE_2D_ARRAY => TextureTarget::Tex2DArray,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return None;
            }
        };
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        match self.textures.get(&id) {
            Some(tex) if tex.target == expected => Some(id),
            _ => {
                self.set_error(constants::INVALID_OPERATION);
                None
            }
        }
    }

    /// `glTexImage3D` for `TEXTURE_3D` and `TEXTURE_2D_ARRAY`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_3d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || width < 0 || height < 0 || depth < 1 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(id) = self.volume_target(target_gl) else { return };
        // A 2D array caps its layer count; a 3D texture is bounded by `MAX_TEXTURE_DIM`.
        let is_array = self
            .textures
            .get(&id)
            .is_some_and(|t| t.target == TextureTarget::Tex2DArray);
        if is_array && depth as u32 > MAX_ARRAY_TEXTURE_LAYERS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let fmt = internal_tex_format(internal_fmt, format);
        let dtype = match TexDataType::from_gl(ty) {
            Some(dtype) => dtype,
            None if fmt.is_depth()
                && matches!(ty, constants::UNSIGNED_SHORT | constants::UNSIGNED_INT) =>
            {
                TexDataType::Float
            }
            None => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        let (w, h, d) = (width as u32, height as u32, depth as u32);
        let Some(tex) = self.textures.get(&id) else { return };
        let old = tex.level_bytes(0, level as usize);
        let old_total = tex.byte_size();
        // Charge the packed stored size, which is 4 B/texel for depth and narrow formats.
        let new = Texture::estimate_stored_bytes(w, h, d, fmt, format, dtype);
        if !self.fits_after_eviction(old, new, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        let unpack = self.unpack;
        let uploaded = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            tex.upload_3d(level as usize, w, h, d, fmt, format, dtype, data, unpack)
        };
        if let Err(code) = uploaded {
            self.set_error(code);
            return;
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level as usize, data.is_none());
        self.refresh_framebuffers_using_texture_image(id, 0, level as usize, usize::MAX);
    }

    /// `glTexSubImage3D` for `TEXTURE_3D` and `TEXTURE_2D_ARRAY`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_3d(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        data: &[u8],
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || x < 0 || y < 0 || z < 0 || width < 0 || height < 0 || depth < 1 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(id) = self.volume_target(target_gl) else { return };
        let Some(dtype) = TexDataType::from_gl(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let Some(tex) = self.textures.get(&id) else { return };
        let internal = tex.level_format(0, level as usize).unwrap_or(TexFormat::Rgba8);
        let per_texel = Texture::storage_bytes_per_texel(internal, format, dtype);
        let transient =
            Self::volume_bytes(width as u32, height as u32, depth as u32, per_texel);
        if transient > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        // A partial write expands a packed level to 4 B/texel RGBA, so refuse the promotion
        // before it allocates and charge the retained delta after it lands.
        let (old_total, extra) = {
            let Some(tex) = self.textures.get(&id) else { return };
            (tex.byte_size(), tex.level_writable_extra_bytes(0, level as usize))
        };
        if self.memory_bytes.saturating_add(extra) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let unpack = self.unpack;
        let written = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            tex.sub_image_3d(
                level as usize,
                x as u32,
                y as u32,
                z as u32,
                width as u32,
                height as u32,
                depth as u32,
                format,
                dtype,
                data,
                unpack,
            )
        };
        if let Err(code) = written {
            self.set_error(code);
            return;
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level as usize, false);
        self.refresh_framebuffers_using_texture_image(id, 0, level as usize, usize::MAX);
    }

    /// `glTexStorage3D` for `TEXTURE_3D` and `TEXTURE_2D_ARRAY`.
    pub fn tex_storage_3d(
        &mut self,
        target_gl: u32,
        levels: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
    ) {
        if self.lost() {
            return;
        }
        if levels <= 0 || width < 0 || height < 0 || depth < 1 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let (w, h, d) = (width as u32, height as u32, depth as u32);
        let is_array = target_gl == constants::TEXTURE_2D_ARRAY;
        // A 2D array's layer count is not a mip dimension and is capped at 256 layers.
        if is_array && d > MAX_ARRAY_TEXTURE_LAYERS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let max_levels = if is_array {
            max_mip_levels(w.max(h))
        } else {
            max_mip_levels(w.max(h).max(d))
        };
        if levels as usize > MAX_TEXTURE_MIP_LEVELS || levels as usize > max_levels {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(id) = self.volume_target(target_gl) else { return };
        let fmt = internal_tex_format(internal_fmt, constants::RGBA);
        let Some(tex) = self.textures.get(&id) else { return };
        let mut new = 0usize;
        let (mut lw, mut lh, mut ld) = (w, h, d);
        for _ in 0..levels {
            new = new.saturating_add(Texture::estimate_storage_level_bytes(lw, lh, ld, fmt));
            lw = (lw / 2).max(1);
            lh = (lh / 2).max(1);
            // Only a 3D texture halves depth; an array keeps every layer at every level.
            if !is_array {
                ld = (ld / 2).max(1);
            }
        }
        let old = tex.byte_size();
        let used = self.memory_used_bytes();
        if used.saturating_sub(old).saturating_add(new) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        let allocated = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            tex.storage_3d(levels as u32, fmt, w, h, d)
        };
        if let Err(code) = allocated {
            self.set_error(code);
            return;
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old, new_total);
        self.set_texture_zero_levels(id, levels as usize, true);
        self.refresh_framebuffers_using_texture(id);
    }

    /// `glCopyTexSubImage3D`: copies a read-framebuffer rectangle into one layer.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_sub_image_3d(
        &mut self,
        target_gl: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        zoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        if self.lost() {
            return;
        }
        if level < 0
            || xoffset < 0
            || yoffset < 0
            || zoffset < 0
            || width < 0
            || height < 0
        {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(id) = self.volume_target(target_gl) else { return };
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        if self.check_framebuffer_status(constants::READ_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let read_id = self.bound_read_fbo;
        let Some(read_plane) = self.require_read_plane(read_id) else { return };
        // The decoder allocates 8 B/texel for RGBA16F and 16 B/texel for float/integer levels.
        let per_texel = self
            .textures
            .get(&id)
            .and_then(|t| t.level_format(0, level as usize))
            .map_or(4, |fmt| match fmt {
                TexFormat::Rgba16F => 8,
                f if f.is_float() || f.is_integer() => 16,
                _ => 4,
            });
        if Self::volume_bytes(width as u32, height as u32, 1, per_texel)
            > self.max_memory_bytes
        {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        // A partial write expands a packed level to 4 B/texel RGBA, so refuse the promotion
        // before it allocates and charge the retained delta after it lands.
        let (old_total, extra) = {
            let Some(tex) = self.textures.get(&id) else { return };
            (tex.byte_size(), tex.level_writable_extra_bytes(0, level as usize))
        };
        if self.memory_bytes.saturating_add(extra) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let read_id = self.bound_read_fbo;
        // `read_attachment_*` needs the evicted read target back before it reads pixels.
        self.ensure_fbo_hydrated(read_id);
        self.sync_framebuffer(read_id);
        let bytes = self.read_attachment_rgba8(read_id, read_plane, x, y, width, height);
        let written = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            tex.sub_image_3d(
                level as usize,
                xoffset as u32,
                yoffset as u32,
                zoffset as u32,
                width as u32,
                height as u32,
                1,
                constants::RGBA,
                TexDataType::UnsignedByte,
                &bytes,
                UnpackParams::default(),
            )
        };
        match written {
            Ok(()) => {
                let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
                self.adjust_memory(old_total, new_total);
                self.set_texture_level_zero(id, level as usize, false);
                self.refresh_framebuffers_using_texture_image(
                    id,
                    0,
                    level as usize,
                    zoffset as usize,
                );
            }
            Err(code) => self.set_error(code),
        }
    }

    pub fn generate_mipmap(&mut self, target_gl: u32) {
        if self.lost() {
            return;
        }
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Flush pending draws into level 0 before deriving the mip chain from it.
        self.sync_texture_attachments(id);
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let (base_width, base_height) = tex.base_dims();
        // ES 3.0 §3.8.9: the level-base array must be specified, so a missing or empty
        // level 0 is INVALID_OPERATION instead of an empty chain.
        if base_width == 0 || base_height == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let is_2d_or_cube =
            matches!(tex.target, TextureTarget::Tex2D | TextureTarget::CubeMap);
        // WebGL 1 rejects mip generation for a non-power-of-two texture.
        if self.api == GlApi::WebGl1
            && is_2d_or_cube
            && !(base_width.is_power_of_two() && base_height.is_power_of_two())
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let faces = match tex.target {
            TextureTarget::CubeMap => 6usize,
            TextureTarget::Tex2D | TextureTarget::Tex2DArray | TextureTarget::Tex3D => 1usize,
        };
        let base: usize = (0..faces).map(|face| tex.level_bytes(face, 0)).sum();
        let old_total = tex.byte_size();
        let old_sublevels = old_total.saturating_sub(base);
        let delta = tex.estimate_mipmap_delta_bytes();
        if !self.fits_after_eviction(old_sublevels, delta, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let Some(tex) = self.textures.get_mut(&id) else { return };
        tex.generate_mipmaps();
        if self.quality.rgb565_diffuse {
            tex.pack_rgb565_diffuse();
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        let zero0 = self.texture_level_is_zero(id, 0);
        let levels = self.textures.get(&id).map_or(0, Texture::mip_count);
        self.set_texture_zero_levels(id, levels, zero0);
    }

    /// Reads the bound read framebuffer's read buffer as tightly packed RGBA8.
    /// Backing rect covering a logical read rect, rounded outward so no sample is lost.
    fn backing_read(&self, x: i32, y: i32, width: i32, height: i32) -> BackingRead {
        let logical = [x, y, width, height];
        if !self.display_capped() {
            return BackingRead { logical, backing: logical };
        }
        let (lw, lh) = (self.logical_width, self.logical_height);
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        let x0 = Self::to_backing(x, lw, bw);
        let y0 = Self::to_backing(y, lh, bh);
        let x1 = Self::to_backing_ceil(x.saturating_add(width), lw, bw);
        let y1 = Self::to_backing_ceil(y.saturating_add(height), lh, bh);
        BackingRead {
            logical,
            backing: [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)],
        }
    }

    /// Maps one logical coordinate onto its backing pixel, rounded up.
    fn to_backing_ceil(value: i32, logical: u32, backing: u32) -> i32 {
        if logical == 0 {
            return 0;
        }
        let scaled = i64::from(value) * i64::from(backing);
        (-((-scaled).div_euclid(i64::from(logical)))) as i32
    }

    /// Nearest-samples a covering backing read into the requested logical texels.
    fn resample_backing_texels<T: Copy + Default>(
        &self,
        src: &[T],
        read: BackingRead,
        texel: usize,
    ) -> Vec<T> {
        let BackingRead { logical, backing } = read;
        let (x, y, width, height) = (logical[0], logical[1], logical[2], logical[3]);
        let (cols, rows) = (backing[2].max(0) as usize, backing[3].max(0) as usize);
        let (out_cols, out_rows) = (width.max(0) as usize, height.max(0) as usize);
        let mut out = vec![T::default(); out_cols * out_rows * texel];
        if cols == 0 || rows == 0 || texel == 0 {
            return out;
        }
        let (lw, lh) = (self.logical_width, self.logical_height);
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        for row in 0..out_rows {
            let sy = Self::to_backing(y.saturating_add(row as i32), lh, bh) - backing[1];
            if !(0..rows as i32).contains(&sy) {
                continue;
            }
            for col in 0..out_cols {
                let sx = Self::to_backing(x.saturating_add(col as i32), lw, bw) - backing[0];
                if !(0..cols as i32).contains(&sx) {
                    continue;
                }
                let from = (sy as usize * cols + sx as usize) * texel;
                let to = (row * out_cols + col) * texel;
                if let (Some(sample), Some(slot)) =
                    (src.get(from..from + texel), out.get_mut(to..to + texel))
                {
                    slot.copy_from_slice(sample);
                }
            }
        }
        out
    }

    fn read_attachment_rgba8(
        &self,
        fbo_id: u32,
        plane: usize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Vec<u8> {
        if fbo_id == 0 {
            if !self.display_capped() {
                return self.default_target.read_pixels_rgba8_aligned(
                    plane, x, y, width, height, 4,
                );
            }
            let read = self.backing_read(x, y, width, height);
            let [bx, by, bw, bh] = read.backing;
            let src = self.default_target.read_pixels_rgba8_aligned(plane, bx, by, bw, bh, 4);
            self.resample_backing_texels(&src, read, 4)
        } else {
            self.framebuffers.get(&fbo_id).map_or_else(Vec::new, |fbo| {
                fbo.target.read_pixels_rgba8_aligned(plane, x, y, width, height, 4)
            })
        }
    }

    /// Reads the bound read framebuffer's read buffer as raw RGBA f32.
    fn read_attachment_rgba32f(
        &self,
        fbo_id: u32,
        plane: usize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Vec<f32> {
        if fbo_id == 0 {
            if !self.display_capped() {
                return self.default_target.read_pixels_rgba32f(plane, x, y, width, height, 4);
            }
            let read = self.backing_read(x, y, width, height);
            let [bx, by, bw, bh] = read.backing;
            let src = self.default_target.read_pixels_rgba32f(plane, bx, by, bw, bh, 4);
            self.resample_backing_texels(&src, read, 4)
        } else {
            self.framebuffers.get(&fbo_id).map_or_else(Vec::new, |fbo| {
                fbo.target.read_pixels_rgba32f(plane, x, y, width, height, 4)
            })
        }
    }

    /// `glCopyTexImage2D`: reads the read framebuffer into a texture level.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if width as u32 > MAX_TEXTURE_DIM || height as u32 > MAX_TEXTURE_DIM {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some((face, expected)) = self.resolve_face(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let id = self.bound_texture_id();
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if tex.target != expected {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        if self.check_framebuffer_status(constants::READ_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let read_id = self.bound_read_fbo;
        let Some(read_plane) = self.require_read_plane(read_id) else { return };
        // Flush pending draws into this texture before its level is replaced.
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let fmt = internal_tex_format(internal_fmt, constants::RGBA);
        let is_float = fmt.is_float();
        let old = tex.level_bytes(face, level as usize);
        let old_total = tex.byte_size();
        let new = if fmt == TexFormat::Rgba16F {
            (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(8)
        } else {
            Texture::estimate_upload_bytes(width as u32, height as u32, is_float)
        };
        let used = self.memory_used_bytes();
        if used.saturating_sub(old).saturating_add(new) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        // `read_attachment_*` returns GL bottom-up rows and texture row 0 is the GL bottom row,
        // so the unflipped upload preserves orientation.
        // `read_attachment_*` needs the evicted read target back before it reads pixels.
        self.ensure_fbo_hydrated(read_id);
        self.sync_framebuffer(read_id);
        if fmt == TexFormat::Rgba16F {
            let floats = self.read_attachment_rgba32f(read_id, read_plane, x, y, width, height);
            let mut halves = vec![0u8; floats.len().saturating_mul(2)];
            f32_to_f16_slice(&floats, &mut halves);
            if let Some(tex) = self.textures.get_mut(&id) {
                if tex
                    .upload_2d(
                        face,
                        level as usize,
                        width as u32,
                        height as u32,
                        TexFormat::Rgba16F,
                        TexDataType::HalfFloat,
                        Some(&halves),
                        UnpackParams::default(),
                    )
                    .is_err()
                {
                    self.set_error(constants::INVALID_VALUE);
                }
            }
        } else if is_float {
            let floats = self.read_attachment_rgba32f(read_id, read_plane, x, y, width, height);
            if let Some(tex) = self.textures.get_mut(&id) {
                if tex
                    .upload_rgba32f(
                        face,
                        level as usize,
                        width as u32,
                        height as u32,
                        &floats,
                    )
                    .is_err()
                {
                    self.set_error(constants::INVALID_VALUE);
                }
            }
        } else {
            let bytes = self.read_attachment_rgba8(read_id, read_plane, x, y, width, height);
            if let Some(tex) = self.textures.get_mut(&id) {
                if tex
                    .upload_2d(
                        face,
                        level as usize,
                        width as u32,
                        height as u32,
                        fmt,
                        TexDataType::UnsignedByte,
                        Some(&bytes),
                        UnpackParams::default(),
                    )
                    .is_err()
                {
                    self.set_error(constants::INVALID_VALUE);
                }
            }
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level as usize, false);
        self.refresh_framebuffers_using_texture_image(id, face, level as usize, usize::MAX);
    }

    /// `glCopyTexSubImage2D`: reads the read framebuffer into a sub-rectangle of a level.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_sub_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || xoffset < 0 || yoffset < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some((face, expected)) = self.resolve_face(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let id = self.bound_texture_id();
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if tex.target != expected {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        // Flush pending draws into this texture before patching its level.
        for fbo_id in self.framebuffers_using_texture(id) {
            self.sync_framebuffer(fbo_id);
        }
        if self.check_framebuffer_status(constants::READ_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let read_id = self.bound_read_fbo;
        let Some(read_plane) = self.require_read_plane(read_id) else { return };
        // The decoder allocates 8 B/texel for RGBA16F and 16 B/texel for float/integer levels.
        let per_texel = self
            .textures
            .get(&id)
            .and_then(|t| t.level_format(face, level as usize))
            .map_or(4, |fmt| match fmt {
                TexFormat::Rgba16F => 8,
                f if f.is_float() || f.is_integer() => 16,
                _ => 4,
            });
        let transient = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(per_texel);
        if transient > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        // A partial write expands a packed level to 4 B/texel RGBA, so refuse the promotion
        // before it allocates and charge the retained delta after it lands.
        let (old_total, extra) = {
            let Some(tex) = self.textures.get(&id) else { return };
            (tex.byte_size(), tex.level_writable_extra_bytes(face, level as usize))
        };
        if self.memory_bytes.saturating_add(extra) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let read_id = self.bound_read_fbo;
        // `read_attachment_*` needs the evicted read target back before it reads pixels.
        self.ensure_fbo_hydrated(read_id);
        self.sync_framebuffer(read_id);
        let bytes = self.read_attachment_rgba8(read_id, read_plane, x, y, width, height);
        let written = {
            let Some(tex) = self.textures.get_mut(&id) else { return };
            tex.sub_image_2d(
                face,
                level as usize,
                xoffset as u32,
                yoffset as u32,
                width as u32,
                height as u32,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                &bytes,
                UnpackParams::default(),
            )
        };
        match written {
            Ok(()) => {
                let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
                self.adjust_memory(old_total, new_total);
                self.set_texture_level_zero(id, level as usize, false);
            }
            Err(_) => self.set_error(constants::INVALID_VALUE),
        }
        // Keep attached FBO shadows in sync with the patched level.
        self.refresh_framebuffers_using_texture_image(id, face, level as usize, usize::MAX);
    }

    pub fn create_sampler(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<SamplerState>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.samplers.insert(id, SamplerState::default());
        id
    }

    pub fn delete_sampler(&mut self, id: u32) {
        if self.samplers.remove(&id).is_some() {
            self.adjust_memory(size_of::<SamplerState>(), 0);
        }
        for slot in &mut self.bound_samplers {
            if *slot == id {
                *slot = 0;
            }
        }
    }

    pub fn bind_sampler(&mut self, unit: u32, id: u32) {
        if unit as usize >= MAX_SAMPLERS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if id != 0 && !self.samplers.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.bound_samplers[unit as usize] = id;
    }

    pub fn sampler_parameteri(&mut self, id: u32, pname: u32, param: i32) {
        let result = {
            let Some(state) = self.samplers.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            apply_sampler_param(state, pname, param)
        };
        if let Err(code) = result {
            self.set_error(code);
        }
    }

    fn fbo_for_target(&self, target_gl: u32) -> Option<u32> {
        match target_gl {
            constants::FRAMEBUFFER | constants::DRAW_FRAMEBUFFER => Some(self.bound_draw_fbo),
            constants::READ_FRAMEBUFFER => Some(self.bound_read_fbo),
            _ => None,
        }
    }

    pub fn create_framebuffer(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<FramebufferObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.framebuffers.insert(id, FramebufferObject::new());
        id
    }

    pub fn delete_framebuffer(&mut self, id: u32) {
        self.sync_framebuffer(id);
        self.forget_dirty_fbo(id);
        let removed = self.framebuffers.remove(&id).map_or(0, |f| framebuffer_bytes(&f));
        self.adjust_memory(removed, 0);
        if self.bound_read_fbo == id {
            self.bound_read_fbo = 0;
        }
        if self.bound_draw_fbo == id {
            self.bound_draw_fbo = 0;
        }
    }

    pub fn bind_framebuffer(&mut self, target_gl: u32, id: u32) {
        if id != 0 && !self.framebuffers.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let prev_draw = self.bound_draw_fbo;
        let prev_read = self.bound_read_fbo;
        match target_gl {
            constants::FRAMEBUFFER => {
                self.bound_read_fbo = id;
                self.bound_draw_fbo = id;
            }
            constants::READ_FRAMEBUFFER => self.bound_read_fbo = id,
            constants::DRAW_FRAMEBUFFER => self.bound_draw_fbo = id,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        }
        if (prev_draw != 0 && prev_draw != self.bound_draw_fbo)
            || (prev_read != 0 && prev_read != self.bound_read_fbo)
        {
            self.evict_excess_inactive_fbo_targets();
        }
    }

    pub fn framebuffer_texture_2d(
        &mut self,
        target_gl: u32,
        attachment: u32,
        textarget: u32,
        tex_id: u32,
        level: i32,
    ) {
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if fbo_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if level < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if tex_id != 0 && !self.textures.contains_key(&tex_id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let color_index = if (constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3)
            .contains(&attachment)
        {
            Some((attachment - constants::COLOR_ATTACHMENT0) as usize)
        } else {
            None
        };
        let is_depth = matches!(
            attachment,
            constants::DEPTH_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        let is_stencil = matches!(
            attachment,
            constants::STENCIL_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        if color_index.is_none() && !is_depth && !is_stencil {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let face = match textarget {
            constants::TEXTURE_2D => 0,
            constants::TEXTURE_CUBE_MAP_POSITIVE_X..=constants::TEXTURE_CUBE_MAP_NEGATIVE_Z => {
                (textarget - constants::TEXTURE_CUBE_MAP_POSITIVE_X) as usize
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        // `textarget` must name the bound texture's own target; a layered texture attaches
        // through `framebufferTextureLayer` instead of a 2D face.
        if tex_id != 0 {
            let expected = if textarget == constants::TEXTURE_2D {
                TextureTarget::Tex2D
            } else {
                TextureTarget::CubeMap
            };
            if self.textures.get(&tex_id).is_some_and(|t| t.target != expected) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        let attachment_value = if tex_id == 0 {
            None
        } else {
            Some(Attachment::Texture { id: tex_id, level, face, layer: 0 })
        };
        let unchanged = self.framebuffers.get(&fbo_id).is_some_and(|fbo| match color_index {
            Some(index) => fbo.colors[index] == attachment_value,
            None => {
                (!is_depth || fbo.depth == attachment_value)
                    && (!is_stencil || fbo.stencil == attachment_value)
            }
        });
        self.sync_framebuffer(fbo_id);
        if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
            if let Some(index) = color_index {
                fbo.colors[index] = attachment_value;
            } else {
                if is_depth {
                    fbo.depth = attachment_value;
                }
                if is_stencil {
                    fbo.stencil = attachment_value;
                }
            }
        }
        if unchanged && self.framebuffer_target_usable(fbo_id) {
            return;
        }
        self.refresh_after_attachment_change(fbo_id);
    }

    /// `glFramebufferTextureLayer`: attaches one image of a 2D-array or 3D texture.
    pub fn framebuffer_texture_layer(
        &mut self,
        target_gl: u32,
        attachment: u32,
        tex_id: u32,
        level: i32,
        layer: i32,
    ) {
        if self.lost() {
            return;
        }
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if fbo_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if level < 0 || layer < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if tex_id != 0 && !self.textures.contains_key(&tex_id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let color_index = if (constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3)
            .contains(&attachment)
        {
            Some((attachment - constants::COLOR_ATTACHMENT0) as usize)
        } else {
            None
        };
        let is_depth = matches!(
            attachment,
            constants::DEPTH_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        let is_stencil = matches!(
            attachment,
            constants::STENCIL_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        if color_index.is_none() && !is_depth && !is_stencil {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let attachment_value = if tex_id == 0 {
            None
        } else {
            let Some(tex) = self.textures.get(&tex_id) else { return };
            if !matches!(tex.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            let depth = tex.level_depth(0, level as usize);
            if depth == 0 || layer as u32 >= depth {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
            Some(Attachment::Texture { id: tex_id, level, face: 0, layer: layer as usize })
        };
        let unchanged = self.framebuffers.get(&fbo_id).is_some_and(|fbo| match color_index {
            Some(index) => fbo.colors[index] == attachment_value,
            None => {
                (!is_depth || fbo.depth == attachment_value)
                    && (!is_stencil || fbo.stencil == attachment_value)
            }
        });
        self.sync_framebuffer(fbo_id);
        if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
            if let Some(index) = color_index {
                fbo.colors[index] = attachment_value;
            } else {
                if is_depth {
                    fbo.depth = attachment_value;
                }
                if is_stencil {
                    fbo.stencil = attachment_value;
                }
            }
        }
        if unchanged && self.framebuffer_target_usable(fbo_id) {
            return;
        }
        self.refresh_after_attachment_change(fbo_id);
    }

    pub fn framebuffer_renderbuffer(
        &mut self,
        target_gl: u32,
        attachment: u32,
        rb_target: u32,
        rb_id: u32,
    ) {
        if rb_target != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if fbo_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if rb_id != 0 && !self.renderbuffers.contains_key(&rb_id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let color_index = if (constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3)
            .contains(&attachment)
        {
            Some((attachment - constants::COLOR_ATTACHMENT0) as usize)
        } else {
            None
        };
        let is_depth = matches!(
            attachment,
            constants::DEPTH_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        let is_stencil = matches!(
            attachment,
            constants::STENCIL_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        if color_index.is_none() && !is_depth && !is_stencil {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let attachment_value =
            if rb_id == 0 { None } else { Some(Attachment::Renderbuffer { id: rb_id }) };
        let unchanged = self.framebuffers.get(&fbo_id).is_some_and(|fbo| match color_index {
            Some(index) => fbo.colors[index] == attachment_value,
            None => {
                (!is_depth || fbo.depth == attachment_value)
                    && (!is_stencil || fbo.stencil == attachment_value)
            }
        });
        self.sync_framebuffer(fbo_id);
        if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
            if let Some(index) = color_index {
                fbo.colors[index] = attachment_value;
            } else {
                if is_depth {
                    fbo.depth = attachment_value;
                }
                if is_stencil {
                    fbo.stencil = attachment_value;
                }
            }
        }
        if unchanged && self.framebuffer_target_usable(fbo_id) {
            return;
        }
        self.refresh_after_attachment_change(fbo_id);
    }

    fn attachment_dims(&self, attachment: &Attachment) -> Option<(u32, u32)> {
        match *attachment {
            Attachment::Texture { id, level, face, .. } => {
                // Stored level dims are authoritative: `base_dims >> level` invents a size for
                // a level-only upload and truncates any chain that does not halve exactly.
                let tex = self.textures.get(&id)?;
                tex.level_dims(face, level.max(0) as usize)
            }
            Attachment::Renderbuffer { id } => {
                self.renderbuffers.get(&id).map(|r| (r.width, r.height))
            }
        }
    }

    /// Storage format of one color attachment: float, sRGB, or normalized 8-bit.
    fn attachment_color_format(&self, attachment: &Attachment) -> ColorFormat {
        match *attachment {
            Attachment::Texture { id, level, face, .. } => {
                let level = level.max(0) as usize;
                match self.textures.get(&id).and_then(|t| t.level_format(face, level)) {
                    Some(fmt) if fmt.is_float() => ColorFormat::Rgba32F,
                    Some(fmt) if fmt.is_srgb() => ColorFormat::Srgb8Alpha8,
                    _ => ColorFormat::Rgba8,
                }
            }
            Attachment::Renderbuffer { id } => {
                if self.renderbuffers.get(&id).is_some_and(|r| r.is_float) {
                    ColorFormat::Rgba32F
                } else {
                    ColorFormat::Rgba8
                }
            }
        }
    }

    fn attachment_exists(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture { id, level, face, .. } => self
                .textures
                .get(&id)
                .is_some_and(|t| t.has_level(face, level.max(0) as usize)),
            Attachment::Renderbuffer { id } => self.renderbuffers.contains_key(&id),
        }
    }

    /// True when a depth attachment carries float depth storage or a depth renderbuffer.
    fn depth_attachment_valid(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture { id, level, face, .. } => {
                let level = level.max(0) as usize;
                self.textures
                    .get(&id)
                    .is_some_and(|t| t.level_is_float(face, level) == Some(true))
            }
            Attachment::Renderbuffer { id } => {
                self.renderbuffers.get(&id).is_some_and(|r| r.is_depth)
            }
        }
    }

    /// True when a stencil attachment is a depth-stencil renderbuffer or a depth texture.
    fn stencil_attachment_valid(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture { id, level, face, .. } => self
                .textures
                .get(&id)
                .is_some_and(|t| t.has_level(face, level.max(0) as usize)),
            Attachment::Renderbuffer { id } => self
                .renderbuffers
                .get(&id)
                .is_some_and(|r| r.is_stencil || r.is_depth),
        }
    }

    /// Rebuilds an FBO target with the exact plane count/format, hydrating existing contents.
    fn refresh_framebuffer(&mut self, id: u32) {
        self.refresh_framebuffer_skip(id, 0);
    }

    /// Rebuilds an FBO target, leaving the planes in `skip_hydrate` at their fresh allocation.
    fn refresh_framebuffer_skip(&mut self, id: u32, skip_hydrate: u8) {
        let Some(fbo) = self.framebuffers.get(&id) else { return };
        let colors = fbo.colors;
        let depth = fbo.depth;
        let stencil = fbo.stencil;
        let has_depth = depth.is_some();
        let has_stencil = stencil.is_some();
        let mut dims: Option<(u32, u32)> = None;
        let mut plane_count = 0usize;
        for (index, attachment) in colors.iter().enumerate() {
            if attachment.is_some() {
                plane_count = index + 1;
                if dims.is_none() {
                    dims = self.attachment_dims(attachment.as_ref().unwrap());
                }
            }
        }
        if dims.is_none() {
            if let Some(attachment) = depth.as_ref().or(stencil.as_ref()) {
                dims = self.attachment_dims(attachment);
            }
        }
        let (width, height) = dims.unwrap_or((0, 0));
        let mut formats = [ColorFormat::Rgba8; MAX_MRT_OUTPUTS];
        for (index, attachment) in colors.iter().enumerate() {
            if let Some(attachment) = attachment {
                formats[index] = self.attachment_color_format(attachment);
            }
        }
        // Estimate the exact target size before allocating so an oversized FBO fails cleanly.
        let pixels = (width as usize).saturating_mul(height as usize);
        let mut new = 0usize;
        for format in &formats[..plane_count] {
            new = new.saturating_add(Texture::estimate_upload_bytes(
                width,
                height,
                format.is_float(),
            ));
        }
        if has_depth {
            new = new.saturating_add(pixels.saturating_mul(4));
        }
        if has_stencil {
            new = new.saturating_add(pixels);
        }
        let old = fbo.target.byte_size();
        if !self.fits_after_eviction(old, new, Some(id)) {
            self.set_error(constants::OUT_OF_MEMORY);
            if let Some(fbo) = self.framebuffers.get_mut(&id) {
                fbo.target = empty_target();
            }
            self.adjust_memory(old, 0);
            return;
        }
        type BuildTarget = fn(
            u32,
            u32,
            &[ColorFormat],
            bool,
            bool,
        ) -> Result<RenderTarget, &'static str>;
        let build: BuildTarget = core::hint::black_box(RenderTarget::with_colors);
        let Ok(mut target) =
            build(width, height, &formats[..plane_count], has_depth, has_stencil)
        else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        for (index, attachment) in colors.iter().enumerate() {
            let Some(attachment) = attachment else { continue };
            if skip_hydrate & (1u8 << index) != 0 || self.attachment_is_zero(*attachment) {
                continue;
            }
            let Some(Some(plane)) = target.colors.get_mut(index) else { continue };
            #[cfg(test)]
            {
                self.fbo_hydrate_copies += 1;
            }
            match *attachment {
                Attachment::Texture { id: tex_id, level, face, layer } => {
                    let Some(tex) = self.textures.get(&tex_id) else { continue };
                    let level = level.max(0) as usize;
                    let layered = layer > 0
                        || matches!(tex.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D);
                    match plane {
                        ColorPlane::Rgba8(buf) => {
                            if layered {
                                let _ = tex.copy_layer_rgba8_flipped(level, layer, buf);
                            } else {
                                let _ = tex.copy_level_rgba8_flipped(face, level, buf);
                            }
                        }
                        ColorPlane::Rgba32F(buf) => {
                            if layered {
                                let _ = tex.copy_layer_rgba32f_flipped(level, layer, buf);
                            } else {
                                let _ = tex.copy_level_rgba32f_flipped(face, level, buf);
                            }
                        }
                    }
                }
                Attachment::Renderbuffer { id: rb_id } => {
                    let Some(rb) = self.renderbuffers.get(&rb_id) else { continue };
                    match plane {
                        ColorPlane::Rgba8(buf) => {
                            let count = buf.len().min(rb.data.len());
                            buf[..count].copy_from_slice(&rb.data[..count]);
                        }
                        ColorPlane::Rgba32F(buf) => {
                            let count = buf.len().min(rb.data.len() / 4);
                            for (slot, bytes) in
                                buf.iter_mut().take(count).zip(rb.data.chunks_exact(4))
                            {
                                *slot =
                                    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                            }
                        }
                    }
                }
            }
        }
        if let Some(depth_buf) = target.depth.as_mut() {
            let skipped = skip_hydrate & FBO_DEPTH_DIRTY_BIT != 0;
            let zeroed = depth.is_some_and(|attachment| self.attachment_is_zero(attachment));
            if !skipped && zeroed {
                // A zeroed depth image reads as 0.0, while a fresh target allocates 1.0.
                depth_buf.fill(0.0);
            } else if !skipped {
                #[cfg(test)]
                {
                    self.fbo_hydrate_copies += 1;
                }
                match depth {
                    Some(Attachment::Texture { id: tex_id, level, face, layer }) => {
                        if let Some(tex) = self.textures.get(&tex_id) {
                            let level = level.max(0) as usize;
                            let layered = layer > 0
                                || matches!(
                                    tex.target,
                                    TextureTarget::Tex2DArray | TextureTarget::Tex3D
                                );
                            if layered {
                                let _ = tex.copy_layer_depth_f32_flipped(level, layer, depth_buf);
                            } else {
                                let _ = tex.copy_level_depth_f32_flipped(face, level, depth_buf);
                            }
                        }
                    }
                    Some(Attachment::Renderbuffer { id: rb_id }) => {
                        if let Some(rb) = self.renderbuffers.get(&rb_id) {
                            let count = depth_buf.len().min(rb.data.len() / 4);
                            for (slot, bytes) in
                                depth_buf.iter_mut().take(count).zip(rb.data.chunks_exact(4))
                            {
                                *slot = f32::from_le_bytes([
                                    bytes[0], bytes[1], bytes[2], bytes[3],
                                ]);
                            }
                        }
                    }
                    None => {}
                }
            }
        }
        if let Some(stencil_buf) = target.stencil.as_mut() {
            let skipped = skip_hydrate & FBO_STENCIL_DIRTY_BIT != 0;
            let zeroed = stencil.is_some_and(|attachment| self.attachment_is_zero(attachment));
            if !skipped && !zeroed {
                if let Some(Attachment::Renderbuffer { id: rb_id }) = stencil {
                    #[cfg(test)]
                    {
                        self.fbo_hydrate_copies += 1;
                    }
                    if let Some(rb) = self.renderbuffers.get(&rb_id) {
                        let count = stencil_buf.len().min(rb.data.len());
                        stencil_buf[..count].copy_from_slice(&rb.data[..count]);
                    }
                }
            }
        }
        // Hydrated planes hold texture/renderbuffer bytes, not the allocation's clear value.
        type InvalidateClean = fn(&mut RenderTarget);
        let invalidate: InvalidateClean =
            core::hint::black_box(RenderTarget::invalidate_all_clean);
        invalidate(&mut target);
        let new_bytes = target.byte_size();
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.target = target;
            // Keep an explicit `drawBuffers`/`readBuffer` mapping; only seed defaults once.
            if !fbo.draw_buffers_explicit {
                for (index, slot) in fbo.draw_buffers.iter_mut().enumerate() {
                    *slot = if colors[index].is_some() { Some(index) } else { None };
                }
            }
            fbo.fbo_dirty_mask = 0;
            fbo.dirty_listed = false;
            fbo.target_evicted = false;
            fbo.attachments_stale = false;
        }
        self.forget_dirty_fbo(id);
        self.adjust_memory(old, new_bytes);
    }

    /// Rebuilds an FBO target that `evict_inactive_fbo_targets` dropped, from its attachments.
    fn ensure_fbo_hydrated(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        if self
            .framebuffers
            .get(&id)
            .is_some_and(|fbo| fbo.target_evicted || fbo.attachments_stale)
        {
            self.refresh_framebuffer(id);
        }
    }

    /// Rebuilds a stale or evicted target, leaving fully cleared planes unhydrated.
    fn ensure_fbo_hydrated_for_clear(&mut self, id: u32, skip_hydrate: u8) {
        if id == 0 {
            return;
        }
        if self
            .framebuffers
            .get(&id)
            .is_some_and(|fbo| fbo.target_evicted || fbo.attachments_stale)
        {
            self.refresh_framebuffer_skip(id, skip_hydrate);
        }
    }

    /// Drops the shadow target of every unbound FBO after syncing its pixels into the
    /// attachments, so an allocation that would otherwise fail can reuse the memory.
    fn evict_inactive_fbo_targets(&mut self, protect_fbo: Option<u32>) {
        let evictable: Vec<u32> = self
            .framebuffers
            .iter()
            .filter(|(id, fbo)| {
                **id != self.bound_draw_fbo
                    && **id != self.bound_read_fbo
                    && Some(**id) != protect_fbo
                    && fbo.target.byte_size() > 0
            })
            .map(|(id, _)| *id)
            .collect();
        for id in evictable {
            // A stale target no longer matches its attachments, so only live pixels are flushed.
            let stale = self.framebuffers.get(&id).is_some_and(|fbo| fbo.attachments_stale);
            if !stale {
                self.sync_framebuffer(id);
            }
            let old = self.framebuffers.get(&id).map_or(0, |fbo| fbo.target.byte_size());
            if old == 0 {
                continue;
            }
            if let Some(fbo) = self.framebuffers.get_mut(&id) {
                fbo.target = empty_target();
                fbo.target_evicted = true;
                fbo.attachments_stale = false;
            }
            self.adjust_memory(old, 0);
        }
    }

    /// Evicts the largest inactive FBO targets until unbound targets fit the retained cap.
    fn evict_excess_inactive_fbo_targets(&mut self) {
        let mut inactive: Vec<(u32, usize)> = self
            .framebuffers
            .iter()
            .filter_map(|(id, fbo)| {
                let bytes = fbo.target.byte_size();
                if *id != self.bound_draw_fbo
                    && *id != self.bound_read_fbo
                    && bytes > 0
                {
                    Some((*id, bytes))
                } else {
                    None
                }
            })
            .collect();
        let mut total: usize = inactive.iter().map(|(_, bytes)| *bytes).sum();
        if total <= MAX_INACTIVE_FBO_TARGET_BYTES {
            return;
        }
        inactive.sort_by_key(|&(_, bytes)| core::cmp::Reverse(bytes));
        for (id, _) in inactive {
            if total <= MAX_INACTIVE_FBO_TARGET_BYTES {
                break;
            }
            // A stale target no longer matches its attachments, so only live pixels are flushed.
            let stale = self.framebuffers.get(&id).is_some_and(|fbo| fbo.attachments_stale);
            if !stale {
                self.sync_framebuffer(id);
            }
            let old = self.framebuffers.get(&id).map_or(0, |fbo| fbo.target.byte_size());
            if old == 0 {
                continue;
            }
            if let Some(fbo) = self.framebuffers.get_mut(&id) {
                fbo.target = empty_target();
                fbo.target_evicted = true;
                fbo.attachments_stale = false;
            }
            self.adjust_memory(old, 0);
            total = total.saturating_sub(old);
        }
    }

    /// Frees an inactive FBO's target after a detached attachment made it incomplete.
    fn drop_framebuffer_target(&mut self, id: u32) {
        self.forget_dirty_fbo(id);
        let old = self.framebuffers.get(&id).map_or(0, |fbo| fbo.target.byte_size());
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.fbo_dirty_mask = 0;
            fbo.dirty_listed = false;
            fbo.attachments_stale = false;
            if old == 0 {
                return;
            }
            fbo.target = empty_target();
            fbo.target_evicted = false;
        }
        if old != 0 {
            self.adjust_memory(old, 0);
        }
    }

    /// True when an FBO target exists and still matches its attachments.
    fn framebuffer_target_usable(&self, id: u32) -> bool {
        self.framebuffers.get(&id).is_some_and(|fbo| {
            !fbo.target_evicted && !fbo.attachments_stale && fbo.target.byte_size() > 0
        })
    }

    /// Rebuilds an FBO target, or drops it when an inactive FBO became incomplete.
    fn refresh_after_attachment_change(&mut self, id: u32) {
        if id != self.bound_draw_fbo
            && id != self.bound_read_fbo
            && self.framebuffer_status_for_id(id) != constants::FRAMEBUFFER_COMPLETE
        {
            self.drop_framebuffer_target(id);
            return;
        }
        self.refresh_framebuffer(id);
    }

    /// True when `used - old + new` fits the budget, retrying once after evicting inactive
    /// FBO targets. `protect_fbo` keeps the FBO being rebuilt out of the eviction set.
    fn fits_after_eviction(&mut self, old: usize, new: usize, protect_fbo: Option<u32>) -> bool {
        if self
            .memory_used_bytes()
            .saturating_sub(old)
            .saturating_add(new)
            <= self.max_memory_bytes
        {
            return true;
        }
        self.evict_inactive_fbo_targets(protect_fbo);
        self.memory_used_bytes().saturating_sub(old).saturating_add(new)
            <= self.max_memory_bytes
    }

    /// Attachment completeness: the object exists and a cubemap face is cube-complete.
    fn attachment_texture_complete(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture { id, .. } => match self.textures.get(&id) {
                Some(tex) => {
                    tex.target != TextureTarget::CubeMap || tex.is_cube_complete()
                }
                None => false,
            },
            Attachment::Renderbuffer { .. } => true,
        }
    }

    pub fn check_framebuffer_status(&self, target_gl: u32) -> u32 {
        let id = match target_gl {
            constants::FRAMEBUFFER | constants::DRAW_FRAMEBUFFER => self.bound_draw_fbo,
            constants::READ_FRAMEBUFFER => self.bound_read_fbo,
            _ => return constants::FRAMEBUFFER_UNSUPPORTED,
        };
        if id == 0 {
            return constants::FRAMEBUFFER_COMPLETE;
        }
        self.framebuffer_status_for_id(id)
    }

    /// Completeness status of one FBO by object id.
    fn framebuffer_status_for_id(&self, id: u32) -> u32 {
        let Some(fbo) = self.framebuffers.get(&id) else {
            return constants::FRAMEBUFFER_COMPLETE;
        };
        let mut expected: Option<(u32, u32)> = None;
        let mut attached = 0usize;
        for attachment in fbo.colors.iter().flatten() {
            attached += 1;
            if !self.attachment_exists(attachment) || !self.attachment_texture_complete(attachment)
            {
                return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            match self.attachment_dims(attachment) {
                Some((w, h)) if w > 0 && h > 0 => match expected {
                    None => expected = Some((w, h)),
                    Some(existing) if existing != (w, h) => {
                        return constants::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
                    }
                    Some(_) => {}
                },
                _ => return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if let Some(attachment) = fbo.depth.as_ref() {
            attached += 1;
            if !self.attachment_exists(attachment)
                || !self.depth_attachment_valid(attachment)
                || !self.attachment_texture_complete(attachment)
            {
                return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            match self.attachment_dims(attachment) {
                Some((w, h)) if w > 0 && h > 0 => match expected {
                    None => expected = Some((w, h)),
                    Some(existing) if existing != (w, h) => {
                        return constants::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
                    }
                    Some(_) => {}
                },
                _ => return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if let Some(attachment) = fbo.stencil.as_ref() {
            attached += 1;
            if !self.attachment_exists(attachment)
                || !self.stencil_attachment_valid(attachment)
                || !self.attachment_texture_complete(attachment)
            {
                return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            match self.attachment_dims(attachment) {
                Some((w, h)) if w > 0 && h > 0 => {
                    if expected.is_some_and(|existing| existing != (w, h)) {
                        return constants::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
                    }
                }
                _ => return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if attached == 0 {
            return constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
        }
        constants::FRAMEBUFFER_COMPLETE
    }

    pub fn draw_buffers(&mut self, bufs: &[u32]) {
        if bufs.is_empty() || bufs.len() > MAX_MRT_OUTPUTS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let id = self.bound_draw_fbo;
        if id == 0 {
            for &buffer in bufs {
                if !matches!(buffer, constants::NONE | constants::BACK) {
                    self.set_error(constants::INVALID_ENUM);
                    return;
                }
            }
            return;
        }
        let mut mapping: [Option<usize>; MAX_MRT_OUTPUTS] = core::array::from_fn(|_| None);
        for (index, &buffer) in bufs.iter().enumerate() {
            mapping[index] = match buffer {
                constants::NONE => None,
                constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3 => {
                    let attachment = (buffer - constants::COLOR_ATTACHMENT0) as usize;
                    if attachment >= MAX_MRT_OUTPUTS {
                        self.set_error(constants::INVALID_VALUE);
                        return;
                    }
                    Some(attachment)
                }
                _ => {
                    self.set_error(constants::INVALID_ENUM);
                    return;
                }
            };
        }
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.draw_buffers = mapping;
            fbo.draw_buffers_explicit = true;
        }
    }

    pub fn read_buffer(&mut self, src: u32) {
        let id = self.bound_read_fbo;
        let mapped = match src {
            constants::NONE => ReadBuffer::None,
            constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3 => {
                if id == 0 {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                ReadBuffer::Attachment((src - constants::COLOR_ATTACHMENT0) as usize)
            }
            constants::BACK if id == 0 => ReadBuffer::Attachment(0),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        if id == 0 {
            self.default_read_buffer = mapped;
            return;
        }
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.read_buffer = mapped;
        }
    }

    /// Color plane the read paths sample, or `None` when `READ_BUFFER` is `NONE`.
    fn read_plane(&self, fbo_id: u32) -> Option<usize> {
        let selection = if fbo_id == 0 {
            self.default_read_buffer
        } else {
            self.framebuffers.get(&fbo_id).map_or(ReadBuffer::Default, |fbo| fbo.read_buffer)
        };
        match selection {
            ReadBuffer::Default => Some(0),
            ReadBuffer::None => None,
            ReadBuffer::Attachment(index) => Some(index),
        }
    }

    /// Resolves the read plane, raising `INVALID_OPERATION` when `READ_BUFFER` is `NONE`.
    fn require_read_plane(&mut self, fbo_id: u32) -> Option<usize> {
        let plane = self.read_plane(fbo_id);
        if plane.is_none() {
            self.set_error(constants::INVALID_OPERATION);
        }
        plane
    }

    /// Color plane draw-buffer slot `slot` writes, or `None` when the slot is `NONE`.
    fn draw_buffer_plane(&self, fbo_id: u32, slot: usize) -> Option<usize> {
        if fbo_id == 0 {
            // The default framebuffer has one draw buffer; every later slot stays `NONE`.
            return (slot == 0).then_some(0);
        }
        self.framebuffers
            .get(&fbo_id)
            .and_then(|fbo| fbo.draw_buffers.get(slot).copied().flatten())
    }

    /// `glInvalidateFramebuffer`: validated no-op; contents become undefined per spec.
    pub fn invalidate_framebuffer(&mut self, target_gl: u32, attachments: &[u32]) {
        if self.fbo_for_target(target_gl).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if !attachments.iter().all(|&a| Self::is_attachment_enum(a)) {
            self.set_error(constants::INVALID_ENUM);
        }
    }

    /// `glInvalidateSubFramebuffer`: validated no-op; contents become undefined per spec.
    pub fn invalidate_sub_framebuffer(
        &mut self,
        target_gl: u32,
        attachments: &[u32],
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        if self.fbo_for_target(target_gl).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        // `x`/`y` are accepted unvalidated: they do not affect the no-op outcome.
        let _ = (x, y);
        if !attachments.iter().all(|&a| Self::is_attachment_enum(a)) {
            self.set_error(constants::INVALID_ENUM);
        }
    }

    /// True for the attachment enums `glInvalidateFramebuffer` accepts.
    fn is_attachment_enum(attachment: u32) -> bool {
        matches!(
            attachment,
            constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3
                | constants::DEPTH
                | constants::STENCIL
                | constants::DEPTH_STENCIL_ATTACHMENT
        )
    }

    pub fn create_renderbuffer(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<RenderbufferObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.renderbuffers.insert(
            id,
            RenderbufferObject {
                width: 0,
                height: 0,
                data: Vec::new(),
                is_float: false,
                is_depth: false,
                is_stencil: false,
                zeroed: true,
                samples: 0,
                internal_fmt: constants::RGBA8,
            },
        );
        id
    }

    pub fn delete_renderbuffer(&mut self, id: u32) {
        let affected: Vec<u32> = self
            .framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_renderbuffer(*fbo_id, id))
            .collect();
        for &fbo_id in &affected {
            self.sync_framebuffer(fbo_id);
        }
        let removed = self.renderbuffers.remove(&id).map_or(0, |r| renderbuffer_bytes(&r));
        self.adjust_memory(removed, 0);
        if self.bound_renderbuffer == id {
            self.bound_renderbuffer = 0;
        }
        for fbo in self.framebuffers.values_mut() {
            for attachment in &mut fbo.colors {
                if matches!(attachment, Some(Attachment::Renderbuffer { id: r }) if *r == id) {
                    *attachment = None;
                }
            }
            if matches!(fbo.depth, Some(Attachment::Renderbuffer { id: r }) if r == id) {
                fbo.depth = None;
            }
            if matches!(fbo.stencil, Some(Attachment::Renderbuffer { id: r }) if r == id) {
                fbo.stencil = None;
            }
        }
        for fbo_id in affected {
            self.refresh_after_attachment_change(fbo_id);
        }
    }

    pub fn bind_renderbuffer(&mut self, target_gl: u32, id: u32) {
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if id != 0 && !self.renderbuffers.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.bound_renderbuffer = id;
    }

    pub fn renderbuffer_storage(
        &mut self,
        target_gl: u32,
        internal_fmt: u32,
        width: i32,
        height: i32,
    ) {
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if width < 0
            || height < 0
            || width as u32 > MAX_TARGET_DIM
            || height as u32 > MAX_TARGET_DIM
        {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let id = self.bound_renderbuffer;
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let is_depth = matches!(
            internal_fmt,
            constants::DEPTH_COMPONENT16
                | constants::DEPTH_COMPONENT24
                | constants::DEPTH_COMPONENT32F
                | constants::DEPTH24_STENCIL8
                | constants::DEPTH32F_STENCIL8
        );
        let is_stencil = matches!(
            internal_fmt,
            constants::STENCIL_INDEX8
                | constants::DEPTH24_STENCIL8
                | constants::DEPTH32F_STENCIL8
        );
        let is_float = is_depth
            || matches!(
                internal_fmt,
                constants::RGBA16F
                    | constants::RGBA32F
                    | constants::R16F
                    | constants::R32F
                    | constants::RG16F
                    | constants::RG32F
                    | constants::RGB16F
                    | constants::RGB32F
            );
        let pixels = (width as usize).saturating_mul(height as usize);
        let bytes = if is_depth {
            pixels.saturating_mul(4)
        } else if is_float {
            pixels.saturating_mul(16)
        } else if is_stencil {
            pixels
        } else {
            pixels.saturating_mul(4)
        };
        let old = self.renderbuffers.get(&id).map_or(0, |r| r.data.len());
        if !self.fits_after_eviction(old, bytes, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        if let Some(renderbuffer) = self.renderbuffers.get_mut(&id) {
            renderbuffer.width = width as u32;
            renderbuffer.height = height as u32;
            renderbuffer.data = vec![0; bytes];
            renderbuffer.is_float = is_float;
            renderbuffer.is_depth = is_depth;
            renderbuffer.is_stencil = is_stencil;
            renderbuffer.zeroed = true;
            renderbuffer.samples = 0;
            renderbuffer.internal_fmt = internal_fmt;
        }
        self.adjust_memory(old, bytes);
        // A re-specified renderbuffer changes the size of every FBO that attaches it.
        for fbo_id in self.framebuffers_using_renderbuffer(id) {
            // Flush pending plane writes first: the refresh re-hydrates every plane from its
            // attachment, so an unsynced colour texture would otherwise be rebuilt as zero.
            self.sync_framebuffer(fbo_id);
            self.refresh_framebuffer(fbo_id);
        }
    }

    /// `glRenderbufferStorageMultisample`: validates the sample count and re-specifies storage.
    pub fn renderbuffer_storage_multisample(
        &mut self,
        target_gl: u32,
        samples: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
    ) {
        if self.lost() {
            return;
        }
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if samples < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        // GLES 3.0 requires `samples <= MAX_SAMPLES`; the renderer advertises four.
        if samples as u32 > MAX_SAMPLES {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some((is_float, is_depth, is_stencil, bpp)) = renderbuffer_format(internal_fmt) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if width as u32 > MAX_TARGET_DIM || height as u32 > MAX_TARGET_DIM {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let id = self.bound_renderbuffer;
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let bytes = (width as usize).saturating_mul(height as usize).saturating_mul(bpp);
        let old = self.renderbuffers.get(&id).map_or(0, |r| r.data.len());
        if !self.fits_after_eviction(old, bytes, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        if let Some(renderbuffer) = self.renderbuffers.get_mut(&id) {
            renderbuffer.width = width as u32;
            renderbuffer.height = height as u32;
            renderbuffer.data = vec![0; bytes];
            renderbuffer.is_float = is_float;
            renderbuffer.is_depth = is_depth;
            renderbuffer.is_stencil = is_stencil;
            renderbuffer.zeroed = true;
            renderbuffer.samples = samples as u32;
            renderbuffer.internal_fmt = internal_fmt;
        }
        self.adjust_memory(old, bytes);
        for fbo_id in self.framebuffers_using_renderbuffer(id) {
            self.sync_framebuffer(fbo_id);
            self.refresh_framebuffer(fbo_id);
        }
    }

    /// True when the default drawing buffer is smaller than the logical canvas.
    fn display_capped(&self) -> bool {
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        bw != self.logical_width || bh != self.logical_height
    }

    /// Maps one logical drawing-buffer coordinate onto its backing pixel, floored.
    fn to_backing(value: i32, logical: u32, backing: u32) -> i32 {
        if logical == 0 {
            return 0;
        }
        (i64::from(value) * i64::from(backing)).div_euclid(i64::from(logical)) as i32
    }

    /// Maps a logical `[x, y, w, h]` rect onto backing pixels, extents included.
    fn backing_rect(&self, rect: [i32; 4]) -> [i32; 4] {
        if !self.display_capped() {
            return rect;
        }
        let (lw, lh) = (self.logical_width, self.logical_height);
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        let x0 = Self::to_backing(rect[0], lw, bw);
        let y0 = Self::to_backing(rect[1], lh, bh);
        let x1 = Self::to_backing(rect[0].saturating_add(rect[2]), lw, bw);
        let y1 = Self::to_backing(rect[1].saturating_add(rect[3]), lh, bh);
        [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
    }

    fn scissor_rect(&self) -> Rect {
        // The scissor is logical state, but every caller clips a backing plane with it.
        let rect = if self.bound_draw_fbo == 0 {
            self.backing_rect(self.scissor_box)
        } else {
            self.scissor_box
        };
        Rect { x: rect[0], y: rect[1], w: rect[2], h: rect[3] }
    }

    /// Uploads every dirty color plane and depth/stencil attachment of one FBO.
    fn sync_framebuffer(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        let Some(mask) = self.framebuffers.get(&id).map(|fbo| fbo.fbo_dirty_mask) else {
            return;
        };
        if mask != 0 {
            self.sync_fbo_mask(id, mask);
        }
    }

    /// Records `id` as having dirty planes, listing it while a dirty texture attachment exists.
    fn mark_fbo_dirty_mask(&mut self, id: u32, mask: u8) {
        if id == 0 || mask == 0 {
            return;
        }
        let mut add = false;
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.fbo_dirty_mask |= mask;
            if !fbo.dirty_listed && Self::dirty_texture_mask(fbo, mask) != 0 {
                fbo.dirty_listed = true;
                add = true;
            }
        }
        if add {
            self.dirty_fbos.push(id);
        }
    }

    /// Drops `id` from the dirty list once no dirty texture attachment remains.
    fn forget_dirty_fbo(&mut self, id: u32) {
        if let Some(position) = self.dirty_fbos.iter().position(|&fbo_id| fbo_id == id) {
            self.dirty_fbos.swap_remove(position);
        }
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.dirty_listed = false;
        }
    }

    /// Dirty bits of `fbo` that name a texture attachment, which a sampler can observe.
    fn dirty_texture_mask(fbo: &FramebufferObject, mask: u8) -> u8 {
        let mut out = 0u8;
        for (index, attachment) in fbo.colors.iter().enumerate() {
            if mask & (1u8 << index) != 0
                && matches!(attachment, Some(Attachment::Texture { .. }))
            {
                out |= 1u8 << index;
            }
        }
        if mask & FBO_DEPTH_DIRTY_BIT != 0
            && matches!(fbo.depth, Some(Attachment::Texture { .. }))
        {
            out |= FBO_DEPTH_DIRTY_BIT;
        }
        if mask & FBO_STENCIL_DIRTY_BIT != 0
            && matches!(fbo.stencil, Some(Attachment::Texture { .. }))
        {
            out |= FBO_STENCIL_DIRTY_BIT;
        }
        out
    }

    /// Marks the planes a draw wrote as dirty, limited to the FBO's attached planes.
    fn mark_fbo_draw_dirty(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        let mut mask = 0u8;
        if let Some(fbo) = self.framebuffers.get(&id) {
            for slot in fbo.draw_buffers.iter().flatten() {
                let index = *slot;
                if index < MAX_MRT_OUTPUTS
                    && fbo.target.colors.get(index).is_some_and(Option::is_some)
                {
                    mask |= 1u8 << index;
                }
            }
            if fbo.target.depth.is_some() {
                mask |= FBO_DEPTH_DIRTY_BIT;
            }
            if fbo.target.stencil.is_some() {
                mask |= FBO_STENCIL_DIRTY_BIT;
            }
        }
        self.mark_fbo_dirty_mask(id, mask);
    }

    /// Uploads the selected dirty bits of one FBO into their attached textures/renderbuffers.
    fn sync_fbo_mask(&mut self, id: u32, mask: u8) {
        let mut written = [None; MAX_MRT_OUTPUTS + 2];
        let clean = {
            let Some(fbo) = self.framebuffers.get_mut(&id) else {
                self.forget_dirty_fbo(id);
                return;
            };
            let sync_mask = fbo.fbo_dirty_mask & mask;
            if sync_mask == 0 {
                return;
            }
            let colors = fbo.colors;
            let depth = fbo.depth;
            let stencil = fbo.stencil;
            let (width, height) = (fbo.target.width, fbo.target.height);
            if sync_mask & FBO_DEPTH_DIRTY_BIT != 0 {
                fbo.target.materialize_depth();
            }
            if sync_mask & FBO_STENCIL_DIRTY_BIT != 0 {
                fbo.target.materialize_stencil();
            }
            for index in 0..MAX_MRT_OUTPUTS {
                if sync_mask & (1u8 << index) == 0 {
                    continue;
                }
                let Some(attachment) = colors[index] else { continue };
                let Some(plane) = fbo.target.colors.get(index).and_then(Option::as_ref) else {
                    continue;
                };
                written[index] = Some(attachment);
                Self::sync_color_plane_to_attachment(
                    attachment,
                    plane,
                    width,
                    height,
                    &mut self.textures,
                    &mut self.renderbuffers,
                    &mut self.memory_bytes,
                );
            }
            if sync_mask & FBO_DEPTH_DIRTY_BIT != 0 {
                if let Some(depth_buf) = fbo.target.depth.as_ref() {
                    written[MAX_MRT_OUTPUTS] = depth;
                    Self::sync_depth_plane_to_attachment(
                        depth,
                        depth_buf,
                        width,
                        height,
                        &mut self.textures,
                        &mut self.renderbuffers,
                        &mut self.memory_bytes,
                    );
                }
            }
            if sync_mask & FBO_STENCIL_DIRTY_BIT != 0 {
                if let (Some(stencil_buf), Some(Attachment::Renderbuffer { id: rb_id })) =
                    (fbo.target.stencil.as_ref(), stencil)
                {
                    written[MAX_MRT_OUTPUTS + 1] = Some(Attachment::Renderbuffer { id: rb_id });
                    if let Some(rb) = self.renderbuffers.get_mut(&rb_id) {
                        // Depth-stencil renderbuffers keep depth in `data`; stencil is not stored.
                        if !rb.is_depth {
                            let count = stencil_buf.len().min(rb.data.len());
                            rb.data[..count].copy_from_slice(&stencil_buf[..count]);
                            rb.zeroed = false;
                        }
                    }
                }
            }
            fbo.fbo_dirty_mask &= !sync_mask;
            let clean = Self::dirty_texture_mask(fbo, fbo.fbo_dirty_mask) == 0;
            fbo.dirty_listed = !clean;
            clean
        };
        if clean {
            self.forget_dirty_fbo(id);
        }
        for attachment in written.into_iter().flatten() {
            if let Attachment::Texture { id: tex_id, level, .. } = attachment {
                self.set_texture_level_zero(tex_id, level.max(0) as usize, false);
            }
            self.invalidate_other_fbo_targets(id, attachment);
        }
    }

    /// Uploads one color plane into its attached texture or renderbuffer.
    #[allow(clippy::too_many_arguments)]
    fn sync_color_plane_to_attachment(
        attachment: Attachment,
        plane: &ColorPlane,
        width: u32,
        height: u32,
        textures: &mut IdMap<Texture>,
        renderbuffers: &mut IdMap<RenderbufferObject>,
        memory_bytes: &mut usize,
    ) {
        match (attachment, plane) {
            (Attachment::Texture { id: tex_id, level, face, layer }, ColorPlane::Rgba8(buf)) => {
                let Some(texture) = textures.get_mut(&tex_id) else { return };
                let level = level.max(0) as usize;
                // Skip a stale-size writeback so resizing an attachment never shrinks it back.
                if texture.level_dims(face, level) != Some((width, height)) {
                    return;
                }
                let layered = layer > 0
                    || matches!(texture.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D);
                let old_bytes = texture.byte_size();
                if layered {
                    texture.upload_layer_rgba8_flipped(level, layer, width, height, buf);
                } else {
                    texture.upload_2d_flipped(face, level, width, height, buf);
                }
                let new_bytes = texture.byte_size();
                replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
            }
            (Attachment::Texture { id: tex_id, level, face, layer }, ColorPlane::Rgba32F(buf)) => {
                let Some(texture) = textures.get_mut(&tex_id) else { return };
                let level = level.max(0) as usize;
                if texture.level_dims(face, level) != Some((width, height)) {
                    return;
                }
                let layered = layer > 0
                    || matches!(texture.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D);
                let is_f16 = texture.level_format(face, level) == Some(TexFormat::Rgba16F);
                let old_bytes = texture.byte_size();
                if layered {
                    if is_f16 {
                        texture.upload_layer_rgba16f_flipped(level, layer, width, height, buf);
                    } else {
                        texture.upload_layer_rgba32f_flipped(level, layer, width, height, buf);
                    }
                } else if is_f16 {
                    texture.upload_rgba16f_flipped(face, level, width, height, buf);
                } else {
                    texture.upload_rgba32f_flipped(face, level, width, height, buf);
                }
                let new_bytes = texture.byte_size();
                replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
            }
            (Attachment::Renderbuffer { id: rb_id }, ColorPlane::Rgba8(buf)) => {
                if let Some(rb) = renderbuffers.get_mut(&rb_id) {
                    let count = buf.len().min(rb.data.len());
                    rb.data[..count].copy_from_slice(&buf[..count]);
                    rb.zeroed = false;
                }
            }
            (Attachment::Renderbuffer { id: rb_id }, ColorPlane::Rgba32F(buf)) => {
                if let Some(rb) = renderbuffers.get_mut(&rb_id) {
                    let count = buf.len().min(rb.data.len() / 4);
                    for (bytes, value) in rb.data.chunks_exact_mut(4).take(count).zip(buf.iter()) {
                        bytes.copy_from_slice(&value.to_le_bytes());
                    }
                    rb.zeroed = false;
                }
            }
        }
    }

    /// Uploads one depth plane into its attached texture or renderbuffer.
    #[allow(clippy::too_many_arguments)]
    fn sync_depth_plane_to_attachment(
        depth: Option<Attachment>,
        depth_buf: &[f32],
        width: u32,
        height: u32,
        textures: &mut IdMap<Texture>,
        renderbuffers: &mut IdMap<RenderbufferObject>,
        memory_bytes: &mut usize,
    ) {
        match depth {
            Some(Attachment::Texture { id: tex_id, level, face, layer }) => {
                let Some(texture) = textures.get_mut(&tex_id) else { return };
                let level = level.max(0) as usize;
                // Stale-size depth writeback would shrink the texture; skip it.
                if texture.level_dims(face, level) != Some((width, height)) {
                    return;
                }
                let layered = layer > 0
                    || matches!(texture.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D);
                let old_bytes = texture.byte_size();
                if layered {
                    texture.upload_layer_depth_f32_flipped(level, layer, width, height, depth_buf);
                } else {
                    texture.upload_depth_f32_flipped(face, level, width, height, depth_buf);
                }
                let new_bytes = texture.byte_size();
                replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
            }
            Some(Attachment::Renderbuffer { id: rb_id }) => {
                if let Some(rb) = renderbuffers.get_mut(&rb_id) {
                    let count = depth_buf.len().min(rb.data.len() / 4);
                    for (bytes, value) in
                        rb.data.chunks_exact_mut(4).take(count).zip(depth_buf.iter())
                    {
                        bytes.copy_from_slice(&value.to_le_bytes());
                    }
                    rb.zeroed = false;
                }
            }
            None => {}
        }
    }

    /// Dirty bits of one FBO whose attachment references `tex_id`.
    fn dirty_attachment_mask_for_texture(fbo: &FramebufferObject, tex_id: u32) -> u8 {
        let mut mask = 0u8;
        for (index, attachment) in fbo.colors.iter().enumerate() {
            let dirty = fbo.fbo_dirty_mask & (1u8 << index) != 0;
            if dirty && matches!(attachment, Some(Attachment::Texture { id, .. }) if *id == tex_id)
            {
                mask |= 1u8 << index;
            }
        }
        if fbo.fbo_dirty_mask & FBO_DEPTH_DIRTY_BIT != 0
            && matches!(fbo.depth, Some(Attachment::Texture { id, .. }) if id == tex_id)
        {
            mask |= FBO_DEPTH_DIRTY_BIT;
        }
        if fbo.fbo_dirty_mask & FBO_STENCIL_DIRTY_BIT != 0
            && matches!(fbo.stencil, Some(Attachment::Texture { id, .. }) if id == tex_id)
        {
            mask |= FBO_STENCIL_DIRTY_BIT;
        }
        mask
    }

    /// Syncs every dirty attachment of `tex_id`, leaving other planes of those FBOs dirty.
    fn sync_texture_attachments(&mut self, tex_id: u32) {
        if self.dirty_fbos.is_empty() {
            return;
        }
        let mut index = 0;
        while index < self.dirty_fbos.len() {
            let fbo_id = self.dirty_fbos[index];
            let mask = self.framebuffers.get(&fbo_id).map_or(0, |fbo| {
                Self::dirty_attachment_mask_for_texture(fbo, tex_id)
            });
            if mask != 0 {
                let before_len = self.dirty_fbos.len();
                self.sync_fbo_mask(fbo_id, mask);
                if self.dirty_fbos.len() == before_len {
                    index += 1;
                }
            } else {
                index += 1;
            }
        }
    }

    /// True when `tex_id` is attached to any plane of `fbo_id`.
    fn fbo_uses_texture(&self, fbo_id: u32, tex_id: u32) -> bool {
        let Some(fbo) = self.framebuffers.get(&fbo_id) else { return false };
        let color_hit = fbo
            .colors
            .iter()
            .flatten()
            .any(|a| matches!(a, Attachment::Texture { id, .. } if *id == tex_id));
        let depth_hit = matches!(fbo.depth, Some(Attachment::Texture { id, .. }) if id == tex_id);
        let stencil_hit =
            matches!(fbo.stencil, Some(Attachment::Texture { id, .. }) if id == tex_id);
        color_hit || depth_hit || stencil_hit
    }

    /// True when `rb_id` is attached to any plane of `fbo_id`.
    fn fbo_uses_renderbuffer(&self, fbo_id: u32, rb_id: u32) -> bool {
        let Some(fbo) = self.framebuffers.get(&fbo_id) else { return false };
        let color_hit = fbo
            .colors
            .iter()
            .flatten()
            .any(|a| matches!(a, Attachment::Renderbuffer { id } if *id == rb_id));
        let depth_hit =
            matches!(fbo.depth, Some(Attachment::Renderbuffer { id }) if id == rb_id);
        let stencil_hit =
            matches!(fbo.stencil, Some(Attachment::Renderbuffer { id }) if id == rb_id);
        color_hit || depth_hit || stencil_hit
    }

    /// FBOs whose attachments reference `tex_id`.
    fn framebuffers_using_texture(&self, tex_id: u32) -> Vec<u32> {
        self.framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_texture(*fbo_id, tex_id))
            .collect()
    }

    /// FBOs whose attachments reference `rb_id`.
    fn framebuffers_using_renderbuffer(&self, rb_id: u32) -> Vec<u32> {
        self.framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_renderbuffer(*fbo_id, rb_id))
            .collect()
    }

    /// True when `attachment` names the mutated image; `usize::MAX` fields match any.
    fn attachment_matches_image(
        attachment: Attachment,
        tex_id: u32,
        face: usize,
        level: usize,
        layer: usize,
    ) -> bool {
        match attachment {
            Attachment::Texture { id, level: l, face: f, layer: lay } => {
                id == tex_id
                    && (level == usize::MAX || l.max(0) as usize == level)
                    && (face == usize::MAX || f == face)
                    && (layer == usize::MAX || lay == layer)
            }
            Attachment::Renderbuffer { .. } => false,
        }
    }

    /// True when two attachments name the same texture image or renderbuffer.
    fn same_attachment_image(a: Attachment, b: Attachment) -> bool {
        match (a, b) {
            (
                Attachment::Texture { id, level, face, layer },
                Attachment::Texture {
                    id: other_id,
                    level: other_level,
                    face: other_face,
                    layer: other_layer,
                },
            ) => {
                id == other_id
                    && level.max(0) == other_level.max(0)
                    && face == other_face
                    && layer == other_layer
            }
            (
                Attachment::Renderbuffer { id },
                Attachment::Renderbuffer { id: other_id },
            ) => id == other_id,
            _ => false,
        }
    }

    /// Rebuilds FBOs whose attached image matches the mutated region.
    fn refresh_framebuffers_using_texture_image(
        &mut self,
        tex_id: u32,
        face: usize,
        level: usize,
        layer: usize,
    ) {
        let affected: Vec<u32> = self
            .framebuffers
            .iter()
            .filter(|(_, fbo)| {
                if fbo.target_evicted {
                    return false;
                }
                let hit = |a: Attachment| {
                    Self::attachment_matches_image(a, tex_id, face, level, layer)
                };
                fbo.colors.iter().flatten().any(|a| hit(*a))
                    || fbo.depth.is_some_and(hit)
                    || fbo.stencil.is_some_and(hit)
            })
            .map(|(id, _)| *id)
            .collect();
        for fbo_id in affected {
            self.refresh_framebuffer(fbo_id);
        }
    }

    /// Rebuilds every FBO attached to `tex_id` from the texture's current levels.
    fn refresh_framebuffers_using_texture(&mut self, tex_id: u32) {
        self.refresh_framebuffers_using_texture_image(
            tex_id,
            usize::MAX,
            usize::MAX,
            usize::MAX,
        );
    }

    /// Marks every other FBO that shares the written attachment image as stale.
    #[inline(never)]
    fn invalidate_other_fbo_targets(&mut self, writer_id: u32, attachment: Attachment) {
        for (&fbo_id, fbo) in self.framebuffers.iter_mut() {
            if fbo_id == writer_id || fbo.target_evicted {
                continue;
            }
            let shared = fbo
                .colors
                .iter()
                .flatten()
                .any(|a| Self::same_attachment_image(*a, attachment))
                || fbo
                    .depth
                    .is_some_and(|a| Self::same_attachment_image(a, attachment))
                || fbo
                    .stencil
                    .is_some_and(|a| Self::same_attachment_image(a, attachment));
            if shared {
                fbo.attachments_stale = true;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn blit_framebuffer(
        &mut self,
        src_x0: i32,
        src_y0: i32,
        src_x1: i32,
        src_y1: i32,
        dst_x0: i32,
        dst_y0: i32,
        dst_x1: i32,
        dst_y1: i32,
        mask: u32,
        filter: u32,
    ) {
        if self.lost() {
            return;
        }
        let known = constants::COLOR_BUFFER_BIT
            | constants::DEPTH_BUFFER_BIT
            | constants::STENCIL_BUFFER_BIT;
        if mask & !known != 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if mask == 0 {
            return;
        }
        if self.check_framebuffer_status(constants::READ_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
            || self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
                != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        // Both sides are read below, so an evicted target on either is rebuilt first.
        self.ensure_fbo_hydrated(self.bound_read_fbo);
        self.ensure_fbo_hydrated(self.bound_draw_fbo);
        let linear = match filter {
            constants::NEAREST => false,
            constants::LINEAR => true,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        let wants_color = mask & constants::COLOR_BUFFER_BIT != 0;
        let wants_depth = mask & constants::DEPTH_BUFFER_BIT != 0;
        let wants_stencil = mask & constants::STENCIL_BUFFER_BIT != 0;
        // GLES 3.0 §4.3.2: a depth or stencil blit requires NEAREST filtering.
        if (wants_depth || wants_stencil) && linear {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Extents are computed in i64 so `i32::MAX - (-1)` cannot wrap or panic.
        let src_w = i64::from(src_x1) - i64::from(src_x0);
        let src_h = i64::from(src_y1) - i64::from(src_y0);
        let dst_w = i64::from(dst_x1) - i64::from(dst_x0);
        let dst_h = i64::from(dst_y1) - i64::from(dst_y0);
        let fits_i32 = |v: i64| (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&v);
        if !fits_i32(src_w) || !fits_i32(src_h) || !fits_i32(dst_w) || !fits_i32(dst_h) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let src_rect = [src_x0, src_y0, src_w as i32, src_h as i32];
        let dst_rect = [dst_x0, dst_y0, dst_w as i32, dst_h as i32];
        let src_id = self.bound_read_fbo;
        let dst_id = self.bound_draw_fbo;
        // `readBuffer(NONE)` leaves no color plane to blit from.
        if wants_color && self.read_plane(src_id).is_none() {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // A capped default buffer takes and gives pixels in backing coordinates.
        let src_rect = if src_id == 0 { self.backing_rect(src_rect) } else { src_rect };
        let dst_rect = if dst_id == 0 { self.backing_rect(dst_rect) } else { dst_rect };
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let src_attachment = if src_id == 0 {
            0
        } else {
            self.read_plane(src_id).unwrap_or(0)
        };
        let dst_attachment = if dst_id == 0 {
            0
        } else {
            self.framebuffers
                .get(&dst_id)
                .and_then(|f| f.draw_buffers.iter().flatten().next().copied())
                .unwrap_or(0)
        };
        // A deferred clear leaves the backing plane stale until a reader asks for it.
        if src_id == 0 || dst_id == 0 {
            self.default_target.materialize_all();
        }
        if src_id != 0 {
            if let Some(fbo) = self.framebuffers.get_mut(&src_id) {
                fbo.target.materialize_all();
            }
        }
        let blit = |dst: &mut RenderTarget, src: &RenderTarget| {
            if wants_color {
                dst.blit_color_from(
                    src,
                    src_attachment,
                    dst_attachment,
                    src_rect,
                    dst_rect,
                    linear,
                    scissor,
                );
            }
            if wants_depth {
                dst.blit_depth_from(src, src_rect, dst_rect, scissor);
            }
            if wants_stencil {
                dst.blit_stencil_from(src, src_rect, dst_rect, scissor);
            }
        };
        match (src_id, dst_id) {
            (0, 0) => {
                if wants_color {
                    if let Some(bytes) =
                        self.default_target.snapshot_byte_size(src_attachment, src_rect)
                    {
                        if bytes > self.max_memory_bytes {
                            self.set_error(constants::OUT_OF_MEMORY);
                            return;
                        }
                    }
                    if let Some((temp, translated)) =
                        self.default_target.snapshot_rect(src_attachment, src_rect)
                    {
                        self.default_target.blit_color_from(
                            &temp,
                            0,
                            dst_attachment,
                            translated,
                            dst_rect,
                            linear,
                            scissor,
                        );
                    }
                }
                self.dirty = true;
            }
            (0, dst) => {
                if let Some(fbo) = self.framebuffers.get_mut(&dst) {
                    blit(&mut fbo.target, &self.default_target);
                }
            }
            (src, 0) => {
                if let Some(fbo) = self.framebuffers.get(&src) {
                    blit(&mut self.default_target, &fbo.target);
                }
                self.dirty = true;
            }
            (src, dst) if src != dst => {
                if let Some(mut fbo) = self.framebuffers.remove(&dst) {
                    if let Some(source) = self.framebuffers.get(&src) {
                        blit(&mut fbo.target, &source.target);
                    }
                    self.framebuffers.insert(dst, fbo);
                }
            }
            (src, _) => {
                // A same-FBO depth/stencil blit is left untouched: `RenderTarget` exposes no
                // depth-plane snapshot, so copying through it would alias the source.
                if wants_color {
                    if let Some(fbo) = self.framebuffers.get_mut(&src) {
                        if let Some(bytes) = fbo.target.snapshot_byte_size(src_attachment, src_rect)
                        {
                            if bytes > self.max_memory_bytes {
                                self.set_error(constants::OUT_OF_MEMORY);
                                return;
                            }
                        }
                        if let Some((temp, translated)) =
                            fbo.target.snapshot_rect(src_attachment, src_rect)
                        {
                            fbo.target.blit_color_from(
                                &temp,
                                0,
                                dst_attachment,
                                translated,
                                dst_rect,
                                linear,
                                scissor,
                            );
                        }
                    }
                }
            }
        }
        // An `alpha: false` drawing buffer has no alpha channel, so a color blit lands opaque.
        if dst_id == 0 && !self.alpha && wants_color {
            let rect = crate::target::dst_topdown_region(
                self.default_target.width,
                self.default_target.height,
                dst_rect,
            );
            self.default_target.force_opaque_alpha_rect(rect);
        }
        if dst_id != 0 {
            let mut mask = 0u8;
            if let Some(fbo) = self.framebuffers.get(&dst_id) {
                if wants_color
                    && dst_attachment < MAX_MRT_OUTPUTS
                    && fbo.target.colors.get(dst_attachment).is_some_and(Option::is_some)
                {
                    mask |= 1u8 << dst_attachment;
                }
                if wants_depth && fbo.target.depth.is_some() {
                    mask |= FBO_DEPTH_DIRTY_BIT;
                }
                if wants_stencil && fbo.target.stencil.is_some() {
                    mask |= FBO_STENCIL_DIRTY_BIT;
                }
            }
            self.mark_fbo_dirty_mask(dst_id, mask);
        }
    }

    fn cap_bit(cap: u32) -> Option<u16> {
        let bit = match cap {
            constants::DEPTH_TEST => CAP_DEPTH_TEST,
            constants::STENCIL_TEST => CAP_STENCIL_TEST,
            constants::BLEND => CAP_BLEND,
            constants::CULL_FACE => CAP_CULL_FACE,
            constants::SCISSOR_TEST => CAP_SCISSOR_TEST,
            constants::POLYGON_OFFSET_FILL => CAP_POLYGON_OFFSET_FILL,
            constants::DITHER => 1 << 6,
            constants::SAMPLE_ALPHA_TO_COVERAGE => 1 << 7,
            constants::SAMPLE_COVERAGE => 1 << 8,
            constants::RASTERIZER_DISCARD => 1 << 9,
            _ => return None,
        };
        Some(bit)
    }

    pub fn enable(&mut self, cap: u32) {
        let Some(bit) = Self::cap_bit(cap) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.cap_bits |= bit;
    }

    pub fn disable(&mut self, cap: u32) {
        let Some(bit) = Self::cap_bit(cap) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.cap_bits &= !bit;
    }

    pub fn is_enabled(&self, cap: u32) -> bool {
        Self::cap_bit(cap).is_some_and(|bit| self.cap_bits & bit != 0)
    }

    pub fn viewport(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.viewport = [x, y, width, height];
    }

    pub fn scissor(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.scissor_box = [x, y, width, height];
    }

    pub fn color_mask(&mut self, r: bool, g: bool, b: bool, a: bool) {
        self.color_mask = [r, g, b, a];
    }

    pub fn depth_mask(&mut self, flag: bool) {
        self.depth_mask = flag;
    }

    pub fn depth_func(&mut self, func: u32) {
        if crate::target::CompareFunc::from_gl(func).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        self.depth_func = func;
    }

    pub fn depth_range(&mut self, near: f32, far: f32) {
        if near > far {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.depth_range = [near.clamp(0.0, 1.0), far.clamp(0.0, 1.0)];
    }

    pub fn clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.clear_color_value = [r, g, b, a];
    }

    pub fn clear_depth(&mut self, d: f32) {
        self.clear_depth_value = d.clamp(0.0, 1.0);
    }

    pub fn clear_stencil(&mut self, s: i32) {
        self.clear_stencil_value = s;
    }

    /// Planes a pending unscissored clear overwrites completely, so hydration can skip them.
    fn clear_skip_hydrate_mask(&self, fbo_id: u32, mask: u32) -> u8 {
        if fbo_id == 0 || self.is_enabled(constants::SCISSOR_TEST) {
            return 0;
        }
        let Some(fbo) = self.framebuffers.get(&fbo_id) else { return 0 };
        let mut skip = 0u8;
        if mask & constants::COLOR_BUFFER_BIT != 0 && self.color_mask == [true; 4] {
            for index in fbo.draw_buffers.iter().flatten() {
                if *index < MAX_MRT_OUTPUTS
                    && fbo.colors.get(*index).is_some_and(Option::is_some)
                {
                    skip |= 1u8 << *index;
                }
            }
        }
        if mask & constants::DEPTH_BUFFER_BIT != 0 && self.depth_mask && fbo.depth.is_some() {
            skip |= FBO_DEPTH_DIRTY_BIT;
        }
        if mask & constants::STENCIL_BUFFER_BIT != 0
            && self.stencil_state.front.write_mask == 0xFF
            && fbo.stencil.is_some()
        {
            skip |= FBO_STENCIL_DIRTY_BIT;
        }
        skip
    }

    #[inline(never)]
    pub fn clear(&mut self, mask: u32) {
        if self.lost() {
            return;
        }
        let known = constants::COLOR_BUFFER_BIT
            | constants::DEPTH_BUFFER_BIT
            | constants::STENCIL_BUFFER_BIT;
        if mask & !known != 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let draw_fbo = self.bound_draw_fbo;
        let skip = self.clear_skip_hydrate_mask(draw_fbo, mask);
        self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
        if draw_fbo == 0 {
            // An `alpha: false` drawing buffer has no alpha channel, so clear it opaque.
            let mut color = self.clear_color_value;
            if !self.alpha {
                color[3] = 1.0;
            }
            let color_mask = self.color_mask;
            let depth = self.clear_depth_value;
            let depth_mask = self.depth_mask;
            let stencil_value = (self.clear_stencil_value & 0xFF) as u8;
            let stencil_mask = self.stencil_state.front.write_mask;
            let target = &mut self.default_target;
            if mask & constants::COLOR_BUFFER_BIT != 0 {
                target.clear_color(color, color_mask, scissor);
            }
            if mask & constants::DEPTH_BUFFER_BIT != 0 {
                target.clear_depth(depth, depth_mask, scissor);
            }
            if mask & constants::STENCIL_BUFFER_BIT != 0 {
                target.clear_stencil(stencil_value, stencil_mask, scissor);
            }
            if !self.alpha {
                self.default_target.force_opaque_alpha();
            }
            self.dirty = true;
        } else {
            let color = self.clear_color_value;
            let color_mask = self.color_mask;
            let depth = self.clear_depth_value;
            let depth_mask = self.depth_mask;
            let stencil_value = (self.clear_stencil_value & 0xFF) as u8;
            let stencil_mask = self.stencil_state.front.write_mask;
            let mut dirty_mask = 0u8;
            if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                let draw_buffers = fbo.draw_buffers;
                if mask & constants::COLOR_BUFFER_BIT != 0 {
                    for index in draw_buffers.into_iter().flatten() {
                        if fbo.target.colors.get(index).is_some_and(Option::is_some) {
                            fbo.target.clear_color_attachment(index, color, color_mask, scissor);
                            if index < MAX_MRT_OUTPUTS {
                                dirty_mask |= 1u8 << index;
                            }
                        }
                    }
                }
                if mask & constants::DEPTH_BUFFER_BIT != 0 {
                    fbo.target.clear_depth(depth, depth_mask, scissor);
                    if fbo.target.depth.is_some() {
                        dirty_mask |= FBO_DEPTH_DIRTY_BIT;
                    }
                }
                if mask & constants::STENCIL_BUFFER_BIT != 0 {
                    fbo.target.clear_stencil(stencil_value, stencil_mask, scissor);
                    if fbo.target.stencil.is_some() {
                        dirty_mask |= FBO_STENCIL_DIRTY_BIT;
                    }
                }
            }
            self.mark_fbo_dirty_mask(draw_fbo, dirty_mask);
        }
    }

    /// `glClearBufferfv`: clears one color or depth draw buffer with explicit values.
    pub fn clear_bufferfv(&mut self, buffer: u32, drawbuffer: u32, values: &[f32]) {
        if self.lost() {
            return;
        }
        if self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let draw_fbo = self.bound_draw_fbo;
        match buffer {
            constants::COLOR => {
                let Some(rgba) = values.get(..4) else {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                };
                let rgba = if draw_fbo == 0 && !self.alpha {
                    // An `alpha: false` drawing buffer has no alpha channel, so clear it opaque.
                    [rgba[0], rgba[1], rgba[2], 1.0]
                } else {
                    [rgba[0], rgba[1], rgba[2], rgba[3]]
                };
                // `drawbuffer` is a draw-buffer slot, not an attachment enum: the slot's
                // `drawBuffers` mapping picks the plane, and a `NONE` slot clears nothing.
                let slot = drawbuffer as usize;
                if slot >= MAX_MRT_OUTPUTS {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                let Some(index) = self.draw_buffer_plane(draw_fbo, slot) else { return };
                let mask = self.color_mask;
                let plane_bit = if index < MAX_MRT_OUTPUTS { 1u8 << index } else { 0 };
                let skip = self.clear_skip_hydrate_mask(draw_fbo, constants::COLOR_BUFFER_BIT)
                    & plane_bit;
                self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
                if draw_fbo == 0 {
                    self.default_target.clear_color_attachment(index, rgba, mask, scissor);
                    self.dirty = true;
                } else {
                    let dirty = if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                        fbo.target.clear_color_attachment(index, rgba, mask, scissor);
                        if index < MAX_MRT_OUTPUTS
                            && fbo.target.colors.get(index).is_some_and(Option::is_some)
                        {
                            1u8 << index
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    self.mark_fbo_dirty_mask(draw_fbo, dirty);
                }
            }
            constants::DEPTH => {
                let Some(&depth) = values.first() else {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                };
                // The depth plane is not indexed: only draw buffer 0 is defined.
                if drawbuffer != 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                let mask = self.depth_mask;
                let skip = self.clear_skip_hydrate_mask(draw_fbo, constants::DEPTH_BUFFER_BIT);
                self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
                if draw_fbo == 0 {
                    self.default_target.clear_depth(depth, mask, scissor);
                    self.dirty = true;
                } else {
                    let dirty = if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                        fbo.target.clear_depth(depth, mask, scissor);
                        if fbo.target.depth.is_some() { FBO_DEPTH_DIRTY_BIT } else { 0 }
                    } else {
                        0
                    };
                    self.mark_fbo_dirty_mask(draw_fbo, dirty);
                }
            }
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    /// `glClearBufferfi`: clears a depth-stencil buffer with explicit depth and stencil values.
    pub fn clear_bufferfi(&mut self, buffer: u32, drawbuffer: u32, depth: f32, stencil: i32) {
        if self.lost() {
            return;
        }
        if buffer != constants::DEPTH_STENCIL {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if drawbuffer != 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let draw_fbo = self.bound_draw_fbo;
        let skip = self.clear_skip_hydrate_mask(
            draw_fbo,
            constants::DEPTH_BUFFER_BIT | constants::STENCIL_BUFFER_BIT,
        );
        self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
        let depth_mask = self.depth_mask;
        let stencil_mask = self.stencil_state.front.write_mask;
        let stencil = (stencil & 0xFF) as u8;
        if draw_fbo == 0 {
            self.default_target.clear_depth(depth, depth_mask, scissor);
            self.default_target.clear_stencil(stencil, stencil_mask, scissor);
            self.dirty = true;
        } else {
            let mut dirty = 0u8;
            if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                fbo.target.clear_depth(depth, depth_mask, scissor);
                fbo.target.clear_stencil(stencil, stencil_mask, scissor);
                if fbo.target.depth.is_some() {
                    dirty |= FBO_DEPTH_DIRTY_BIT;
                }
                if fbo.target.stencil.is_some() {
                    dirty |= FBO_STENCIL_DIRTY_BIT;
                }
            }
            self.mark_fbo_dirty_mask(draw_fbo, dirty);
        }
    }

    pub fn blend_func(&mut self, sfactor: u32, dfactor: u32) {
        if dfactor == constants::SRC_ALPHA_SATURATE {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let (Some(src), Some(dst)) = (
            crate::target::BlendFactor::from_gl(sfactor),
            crate::target::BlendFactor::from_gl(dfactor),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.src_rgb = src;
        self.blend_state.dst_rgb = dst;
        self.blend_state.src_alpha = src;
        self.blend_state.dst_alpha = dst;
    }

    pub fn blend_func_separate(
        &mut self,
        src_rgb: u32,
        dst_rgb: u32,
        src_alpha: u32,
        dst_alpha: u32,
    ) {
        if dst_rgb == constants::SRC_ALPHA_SATURATE || dst_alpha == constants::SRC_ALPHA_SATURATE {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let (Some(srgb), Some(drgb), Some(sa), Some(da)) = (
            crate::target::BlendFactor::from_gl(src_rgb),
            crate::target::BlendFactor::from_gl(dst_rgb),
            crate::target::BlendFactor::from_gl(src_alpha),
            crate::target::BlendFactor::from_gl(dst_alpha),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.src_rgb = srgb;
        self.blend_state.dst_rgb = drgb;
        self.blend_state.src_alpha = sa;
        self.blend_state.dst_alpha = da;
    }

    pub fn blend_equation(&mut self, mode: u32) {
        let Some(equation) = crate::target::BlendEquation::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.eq_rgb = equation;
        self.blend_state.eq_alpha = equation;
    }

    pub fn blend_equation_separate(&mut self, rgb: u32, alpha: u32) {
        let (Some(rgb_eq), Some(alpha_eq)) = (
            crate::target::BlendEquation::from_gl(rgb),
            crate::target::BlendEquation::from_gl(alpha),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.eq_rgb = rgb_eq;
        self.blend_state.eq_alpha = alpha_eq;
    }

    pub fn blend_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.blend_state.constant_color =
            [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a.clamp(0.0, 1.0)];
    }

    fn face_pair(&self, face: u32) -> Option<([bool; 2], bool)> {
        match face {
            constants::FRONT => Some(([true, false], false)),
            constants::BACK => Some(([false, true], false)),
            constants::FRONT_AND_BACK => Some(([true, true], true)),
            _ => None,
        }
    }

    pub fn stencil_func(&mut self, func: u32, ref_val: i32, mask: u32) {
        if crate::target::CompareFunc::from_gl(func).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let compare = crate::target::CompareFunc::from_gl(func)
            .unwrap_or(crate::target::CompareFunc::Always);
        for face in [&mut self.stencil_state.front, &mut self.stencil_state.back] {
            face.func = compare;
            face.ref_val = (ref_val & 0xFF) as u8;
            face.read_mask = (mask & 0xFF) as u8;
        }
    }

    pub fn stencil_func_separate(&mut self, face: u32, func: u32, ref_val: i32, mask: u32) {
        if crate::target::CompareFunc::from_gl(func).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let Some((faces, _)) = self.face_pair(face) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let compare = crate::target::CompareFunc::from_gl(func)
            .unwrap_or(crate::target::CompareFunc::Always);
        if faces[0] {
            self.stencil_state.front.func = compare;
            self.stencil_state.front.ref_val = (ref_val & 0xFF) as u8;
            self.stencil_state.front.read_mask = (mask & 0xFF) as u8;
        }
        if faces[1] {
            self.stencil_state.back.func = compare;
            self.stencil_state.back.ref_val = (ref_val & 0xFF) as u8;
            self.stencil_state.back.read_mask = (mask & 0xFF) as u8;
        }
    }

    pub fn stencil_op(&mut self, fail: u32, zfail: u32, zpass: u32) {
        let (Some(fail_op), Some(zfail_op), Some(zpass_op)) = (
            crate::target::StencilOp::from_gl(fail),
            crate::target::StencilOp::from_gl(zfail),
            crate::target::StencilOp::from_gl(zpass),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        for face in [&mut self.stencil_state.front, &mut self.stencil_state.back] {
            face.fail = fail_op;
            face.zfail = zfail_op;
            face.zpass = zpass_op;
        }
    }

    pub fn stencil_op_separate(&mut self, face: u32, fail: u32, zfail: u32, zpass: u32) {
        let (Some(fail_op), Some(zfail_op), Some(zpass_op)) = (
            crate::target::StencilOp::from_gl(fail),
            crate::target::StencilOp::from_gl(zfail),
            crate::target::StencilOp::from_gl(zpass),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let Some((faces, _)) = self.face_pair(face) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if faces[0] {
            self.stencil_state.front.fail = fail_op;
            self.stencil_state.front.zfail = zfail_op;
            self.stencil_state.front.zpass = zpass_op;
        }
        if faces[1] {
            self.stencil_state.back.fail = fail_op;
            self.stencil_state.back.zfail = zfail_op;
            self.stencil_state.back.zpass = zpass_op;
        }
    }

    pub fn stencil_mask(&mut self, mask: u32) {
        self.stencil_state.front.write_mask = (mask & 0xFF) as u8;
        self.stencil_state.back.write_mask = (mask & 0xFF) as u8;
    }

    pub fn stencil_mask_separate(&mut self, face: u32, mask: u32) {
        let Some((faces, _)) = self.face_pair(face) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if faces[0] {
            self.stencil_state.front.write_mask = (mask & 0xFF) as u8;
        }
        if faces[1] {
            self.stencil_state.back.write_mask = (mask & 0xFF) as u8;
        }
    }

    pub fn cull_face(&mut self, mode: u32) {
        if !matches!(
            mode,
            constants::FRONT | constants::BACK | constants::FRONT_AND_BACK
        ) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        self.cull_mode = mode;
    }

    pub fn front_face(&mut self, mode: u32) {
        if !matches!(mode, constants::CW | constants::CCW) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        self.front_face = mode;
    }

    pub fn polygon_offset(&mut self, factor: f32, units: f32) {
        self.polygon_offset_factor = factor;
        self.polygon_offset_units = units;
    }

    pub fn line_width(&mut self, width: f32) {
        if width <= 0.0 || !width.is_finite() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.line_width = width;
    }

    #[cfg(test)]
    fn draw_state_snapshot(&self) -> DrawState {
        let draw_buffers = if self.bound_draw_fbo == 0 {
            [Some(0), None, None, None]
        } else {
            self.framebuffers
                .get(&self.bound_draw_fbo)
                .map_or([Some(0), None, None, None], |f| f.draw_buffers)
        };
        let cull_mode = if !self.is_enabled(constants::CULL_FACE) {
            CullMode::None
        } else {
            match self.cull_mode {
                constants::FRONT => CullMode::Front,
                constants::BACK => CullMode::Back,
                _ => CullMode::FrontAndBack,
            }
        };
        let viewport = if self.bound_draw_fbo == 0 {
            self.backing_rect(self.viewport)
        } else {
            self.viewport
        };
        DrawState {
            viewport: Rect { x: viewport[0], y: viewport[1], w: viewport[2], h: viewport[3] },
            scissor: if self.is_enabled(constants::SCISSOR_TEST) {
                Some(self.scissor_rect())
            } else {
                None
            },
            cull_mode,
            front_face: if self.front_face == constants::CW {
                FrontFace::Cw
            } else {
                FrontFace::Ccw
            },
            depth: DepthState {
                test_enabled: self.is_enabled(constants::DEPTH_TEST),
                write_mask: self.depth_mask,
                func: crate::target::CompareFunc::from_gl(self.depth_func)
                    .unwrap_or(crate::target::CompareFunc::Less),
                range_near: self.depth_range[0],
                range_far: self.depth_range[1],
            },
            stencil: StencilState {
                enabled: self.is_enabled(constants::STENCIL_TEST),
                ..self.stencil_state
            },
            blend: BlendState { enabled: self.is_enabled(constants::BLEND), ..self.blend_state },
            color_mask: self.color_mask,
            polygon_offset_enabled: self.is_enabled(constants::POLYGON_OFFSET_FILL),
            polygon_offset_factor: self.polygon_offset_factor,
            polygon_offset_units: self.polygon_offset_units,
            line_width: self.line_width,
            draw_buffers,
            force_opaque_alpha: self.bound_draw_fbo == 0 && !self.alpha,
        }
    }

    /// Refreshes the context's draw-state scratch so a draw never keeps `DrawState` on stack.
    #[inline(never)]
    fn refresh_draw_state(&mut self) {
        let caps = self.cap_bits;
        let fbo_buffers = if self.bound_draw_fbo == 0 {
            None
        } else {
            self.framebuffers.get(&self.bound_draw_fbo).map(|f| f.draw_buffers)
        };
        let cull_mode = if caps & CAP_CULL_FACE == 0 {
            CullMode::None
        } else {
            match self.cull_mode {
                constants::FRONT => CullMode::Front,
                constants::BACK => CullMode::Back,
                _ => CullMode::FrontAndBack,
            }
        };
        let viewport = if self.bound_draw_fbo == 0 {
            self.backing_rect(self.viewport)
        } else {
            self.viewport
        };
        let scissor = if caps & CAP_SCISSOR_TEST != 0 {
            Some(self.scissor_rect())
        } else {
            None
        };
        let front_face = if self.front_face == constants::CW {
            FrontFace::Cw
        } else {
            FrontFace::Ccw
        };
        let depth = DepthState {
            test_enabled: caps & CAP_DEPTH_TEST != 0,
            write_mask: self.depth_mask,
            func: crate::target::CompareFunc::from_gl(self.depth_func)
                .unwrap_or(crate::target::CompareFunc::Less),
            range_near: self.depth_range[0],
            range_far: self.depth_range[1],
        };
        let stencil = StencilState {
            enabled: caps & CAP_STENCIL_TEST != 0,
            ..self.stencil_state
        };
        let blend = BlendState { enabled: caps & CAP_BLEND != 0, ..self.blend_state };
        let color_mask = self.color_mask;
        let polygon_offset_enabled = caps & CAP_POLYGON_OFFSET_FILL != 0;
        let polygon_offset_factor = self.polygon_offset_factor;
        let polygon_offset_units = self.polygon_offset_units;
        let line_width = self.line_width;
        let force_opaque_alpha = self.bound_draw_fbo == 0 && !self.alpha;
        let state = &mut self.draw_state;
        state.viewport = Rect { x: viewport[0], y: viewport[1], w: viewport[2], h: viewport[3] };
        state.scissor = scissor;
        state.cull_mode = cull_mode;
        state.front_face = front_face;
        state.depth = depth;
        state.stencil = stencil;
        state.blend = blend;
        state.color_mask = color_mask;
        state.polygon_offset_enabled = polygon_offset_enabled;
        state.polygon_offset_factor = polygon_offset_factor;
        state.polygon_offset_units = polygon_offset_units;
        state.line_width = line_width;
        match fbo_buffers {
            Some(buffers) => state.draw_buffers = buffers,
            None => {
                state.draw_buffers = [None; 4];
                state.draw_buffers[0] = Some(0);
            }
        }
        state.force_opaque_alpha = force_opaque_alpha;
    }

    /// Resolves active `(location, slot)` pairs into the draw scratch, splitting per-instance
    /// attributes directly. `None` means an enabled attribute has a missing or deleted buffer.
    fn resolve_active_attribs<'a>(
        buffers: &'a IdMap<BufferObject>,
        vao: &VertexArray,
        active: &[(u32, u32)],
        per_vertex: &mut [ResolvedAttrib],
        per_instance: &mut [ResolvedAttrib],
        data_slices: &mut [&'a [u8]; MAX_VERTEX_ATTRIBS],
    ) -> Option<(usize, usize)> {
        let mut vertex_count = 0;
        let mut instance_count = 0;
        let mut total = 0;
        for &(location, slot) in active {
            let loc = location as usize;
            if loc >= MAX_VERTEX_ATTRIBS || total >= MAX_VERTEX_ATTRIBS {
                continue;
            }
            let Some(attrib) = vao.attribs.get(loc).copied() else { continue };
            let data: &'a [u8] = match buffers.get(&attrib.buffer) {
                Some(buffer) => buffer.data.as_slice(),
                None if attrib.enabled => return None,
                None => &[][..],
            };
            let size = attrib.size.clamp(1, 4) as usize;
            let comp_size = type_size(attrib.ty).unwrap_or(4);
            let stride = if attrib.stride > 0 {
                attrib.stride as usize
            } else {
                size * comp_size
            };
            let resolved = ResolvedAttrib {
                slot: slot as usize,
                enabled: attrib.enabled,
                generic: attrib.generic,
                data_index: total as u8,
                size,
                comp_size,
                stride,
                offset: attrib.offset,
                ty: attrib.ty,
                normalized: attrib.normalized,
                divisor: attrib.divisor,
                is_float: attrib.ty == constants::FLOAT,
            };
            if let Some(entry) = data_slices.get_mut(total) {
                *entry = data;
            }
            if attrib.divisor > 0 {
                if let Some(dst) = per_instance.get_mut(instance_count) {
                    *dst = resolved;
                    instance_count += 1;
                }
            } else if let Some(dst) = per_vertex.get_mut(vertex_count) {
                *dst = resolved;
                vertex_count += 1;
            }
            total += 1;
        }
        Some((vertex_count, instance_count))
    }

    /// Refreshes the per-attribute buffer slices for an unchanged resolved layout.
    fn refresh_data_slices<'a>(
        buffers: &'a IdMap<BufferObject>,
        vao: &VertexArray,
        active: &[(u32, u32)],
        data_slices: &mut [&'a [u8]; MAX_VERTEX_ATTRIBS],
    ) -> bool {
        let mut total = 0usize;
        for &(location, _slot) in active {
            let loc = location as usize;
            if loc >= MAX_VERTEX_ATTRIBS || total >= MAX_VERTEX_ATTRIBS {
                continue;
            }
            let Some(attrib) = vao.attribs.get(loc).copied() else {
                continue;
            };
            let data: &'a [u8] = match buffers.get(&attrib.buffer) {
                Some(buffer) => buffer.data.as_slice(),
                None if attrib.enabled => return false,
                None => &[][..],
            };
            if let Some(entry) = data_slices.get_mut(total) {
                *entry = data;
            }
            total += 1;
        }
        true
    }

    /// Splats disabled attributes once per draw call, since they never change between batches.
    fn splat_generic_attribs(
        attribs: &[ResolvedAttrib],
        inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    ) {
        for attrib in attribs {
            if attrib.enabled {
                continue;
            }
            for (comp, value) in attrib.generic.iter().enumerate() {
                if let Some(dst) = inputs.get_mut(attrib.slot.saturating_add(comp)) {
                    *dst = Lane16::splat_f32(*value);
                }
            }
        }
    }

    /// Fills `inputs` for one 16-lane batch, fetching each instance element at most once.
    #[inline(never)]
    fn fetch_attrib_inputs_instanced(
        per_vertex: &[ResolvedAttrib],
        per_instance: &[ResolvedAttrib],
        data_slices: &[&[u8]; MAX_VERTEX_ATTRIBS],
        indices: &[u32; 16],
        instances: &[u32; 16],
        runs: LaneRuns,
        inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    ) {
        let data_mask = MAX_VERTEX_ATTRIBS - 1;
        if !per_instance.is_empty() {
            match classify_instance_lanes(instances) {
                InstanceLanes::Same(instance) => {
                    for attrib in per_instance {
                        if !attrib.enabled {
                            continue;
                        }
                        let data = data_slices[attrib.data_index as usize & data_mask];
                        if attrib.is_float {
                            write_float_element(
                                attrib,
                                data,
                                instance_base(attrib, instance),
                                inputs,
                            );
                        } else {
                            fetch_generic_instance(attrib, data, instances, inputs);
                        }
                    }
                }
                InstanceLanes::Halves(first, second) => {
                    for attrib in per_instance {
                        if !attrib.enabled {
                            continue;
                        }
                        let data = data_slices[attrib.data_index as usize & data_mask];
                        if attrib.is_float {
                            fetch_float_instance_halves(attrib, data, first, second, inputs);
                        } else {
                            fetch_generic_instance(attrib, data, instances, inputs);
                        }
                    }
                }
                InstanceLanes::Mixed => {
                    for attrib in per_instance {
                        if !attrib.enabled {
                            continue;
                        }
                        let data = data_slices[attrib.data_index as usize & data_mask];
                        if attrib.is_float {
                            fetch_float_instance_runs(attrib, data, instances, inputs);
                        } else {
                            fetch_generic_instance(attrib, data, instances, inputs);
                        }
                    }
                }
            }
        }
        for attrib in per_vertex {
            if !attrib.enabled {
                continue;
            }
            let data = data_slices[attrib.data_index as usize & data_mask];
            if attrib.is_float {
                fetch_float_vertex(attrib, data, indices, runs.sequential, runs.halves, inputs);
            } else {
                fetch_generic_vertex(attrib, data, indices, inputs);
            }
        }
    }

    /// Reads `count` element indices into the shared scratch, reusing its capacity and skipping
    /// the decode when the same element-buffer range is still staged.
    fn read_indices(&mut self, ty: u32, offset: usize, count: usize) -> bool {
        let id = self.vaos.get(&self.bound_vao).map_or(0, |v| v.element_buffer);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        let size = match ty {
            constants::UNSIGNED_BYTE => 1,
            constants::UNSIGNED_SHORT => 2,
            constants::UNSIGNED_INT => 4,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return false;
            }
        };
        let Some((data_len, version)) = self
            .buffers
            .get(&id)
            .map(|buffer| (buffer.data.len(), buffer.version))
        else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let Some(end) = count.checked_mul(size).and_then(|n| offset.checked_add(n)) else {
            self.set_error(constants::INVALID_VALUE);
            return false;
        };
        if end > data_len {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        // The staged index scratch is a draw transient too, so it obeys the same cap.
        if count.saturating_mul(size_of::<u32>()) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        let source = IndexSource {
            buffer: id,
            version,
            ty,
            offset,
            count,
        };
        if self.index_scratch_source == Some(source) && self.index_scratch.len() == count {
            return true;
        }
        #[cfg(test)]
        {
            self.index_decodes += 1;
        }
        let mut out = std::mem::take(&mut self.index_scratch);
        out.clear();
        out.reserve(count);
        let decoded = match self
            .buffers
            .get(&id)
            .and_then(|buffer| buffer.data.get(offset..end))
        {
            Some(bytes) => {
                match size {
                    1 => out.extend(bytes.iter().map(|&byte| byte as u32)),
                    2 => {
                        let (elements, _) = bytes.as_chunks::<2>();
                        out.extend(
                            elements
                                .iter()
                                .map(|&[lo, hi]| u16::from_le_bytes([lo, hi]) as u32),
                        );
                    }
                    _ => {
                        let (elements, _) = bytes.as_chunks::<4>();
                        out.extend(
                            elements
                                .iter()
                                .map(|&[a, b, c, d]| u32::from_le_bytes([a, b, c, d])),
                        );
                    }
                }
                true
            }
            None => false,
        };
        self.recycle_index_scratch(out);
        if !decoded {
            self.index_scratch_source = None;
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        self.index_scratch_source = (self.index_scratch.len() == count).then_some(source);
        true
    }

    /// Fails with `INVALID_FRAMEBUFFER_OPERATION` when the draw FBO is incomplete.
    fn draw_framebuffer_ready(&mut self) -> bool {
        if self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return false;
        }
        // An evicted target is rebuilt from its attachments before the draw writes to it.
        self.ensure_fbo_hydrated(self.bound_draw_fbo);
        true
    }

    /// Caps a draw against the context budget and the per-call vertex cap.
    fn draw_within_budget(&mut self, vertices: usize) -> bool {
        // Chunking prices the compact clip transient against the budget, so only a budget
        // too small for one fixed `ClipVertex`, or a draw past the per-call cap, is refused.
        if self.max_memory_bytes < size_of::<ClipVertex>() || vertices > MAX_TOTAL_DRAW_VERTS {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        true
    }

    /// Compact clip bytes one vertex costs at `varying_slots` varyings, never the 276 B
    /// `ClipVertex`: the buffer grows by exactly `5 + slots` floats per vertex.
    fn clip_bytes_per_vert(varying_slots: usize) -> usize {
        (CLIP_HEADER_FLOATS + varying_slots.min(MAX_VARYING_SLOTS)) * size_of::<f32>()
    }

    /// Varying slots the bound program's compact clip stride carries; 0 without a program.
    fn active_varying_slots(&self) -> usize {
        self.current_program
            .and_then(|pid| self.programs.get(&pid))
            .and_then(|program| program.compiled.as_ref())
            .map_or(0, |compiled| compiled.total_varying_slots as usize)
    }

    /// Clip-vertex transient per streamed chunk: the budget's share at the bound program's
    /// compact stride, capped so one pass never shades an unbounded batch.
    fn draw_chunk_verts(&self) -> usize {
        let bytes = Self::clip_bytes_per_vert(self.active_varying_slots()).max(1);
        (self.max_memory_bytes.min(MAX_DRAW_CHUNK_BYTES) / bytes).clamp(1, MAX_DRAW_CHUNK_VERTS)
    }

    /// Vertices one instanced raster pass may batch at the bound program's compact stride.
    /// The batch is a transient, so it shares the budget with the clip chunk rather than
    /// pinning a fixed 5 MiB inside a context that cannot afford it.
    fn instanced_batch_verts(&self) -> usize {
        let bytes = Self::clip_bytes_per_vert(self.active_varying_slots()).max(1);
        let cap = MAX_INSTANCED_BATCH_BYTES.min(self.max_memory_bytes);
        (cap / bytes).clamp(1, MAX_DRAW_CHUNK_VERTS)
    }

    /// True when a single-pass draw of `vertices` clip vertices fits the context budget.
    fn draw_whole_within_budget(&mut self, vertices: usize) -> bool {
        if vertices.saturating_mul(size_of::<ClipVertex>()) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        true
    }

    /// Draws a primitive that cannot stream, refusing it when one pass exceeds the budget.
    fn draw_unstreamed(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        if !self.draw_whole_within_budget(indices.len()) {
            return;
        }
        self.draw_indices(primitive, indices, base_instance, 1, sequential, dedup_key);
    }

    #[inline(never)]
    pub fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if first < 0 || count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if count == 0 {
            return;
        }
        if !self.draw_within_budget(count as usize) {
            return;
        }
        self.draw_sequential(primitive, first, count as usize, 1);
    }

    #[inline(never)]
    pub fn draw_elements(&mut self, mode: u32, count: i32, ty: u32, offset: usize) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if count == 0 {
            return;
        }
        if !self.draw_within_budget(count as usize) {
            return;
        }
        if !self.read_indices(ty, offset, count as usize) {
            return;
        }
        self.draw_scratch_indices(primitive, 0, 1, false);
    }

    #[inline(never)]
    pub fn draw_arrays_instanced(
        &mut self,
        mode: u32,
        first: i32,
        count: i32,
        instance_count: i32,
    ) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if first < 0 || count < 0 || instance_count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if count == 0 || instance_count == 0 {
            return;
        }
        let vertices = (count as usize).saturating_mul(instance_count as usize);
        if !self.draw_within_budget(vertices) {
            return;
        }
        self.draw_sequential(primitive, first, count as usize, instance_count as u32);
    }

    #[inline(never)]
    pub fn draw_elements_instanced(
        &mut self,
        mode: u32,
        count: i32,
        ty: u32,
        offset: usize,
        instance_count: i32,
    ) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if count < 0 || instance_count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if count == 0 || instance_count == 0 {
            return;
        }
        let vertices = (count as usize).saturating_mul(instance_count as usize);
        if !self.draw_within_budget(vertices) {
            return;
        }
        if !self.read_indices(ty, offset, count as usize) {
            return;
        }
        self.draw_scratch_indices(primitive, 0, instance_count as u32, false);
    }

    #[inline(never)]
    pub fn draw_range_elements(
        &mut self,
        mode: u32,
        start: u32,
        end: u32,
        count: i32,
        ty: u32,
        offset: usize,
    ) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if end < start || count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if count == 0 {
            return;
        }
        if !self.draw_within_budget(count as usize) {
            return;
        }
        if !self.read_indices(ty, offset, count as usize) {
            return;
        }
        self.draw_scratch_indices(primitive, 0, 1, false);
    }

    /// Fills `index_scratch` with `count` indices starting at `base`.
    fn fill_index_scratch(&mut self, base: u32, count: usize) {
        self.index_scratch_source = None;
        self.index_scratch.clear();
        self.index_scratch.reserve(count);
        for i in 0..count {
            self.index_scratch.push(base.wrapping_add(i as u32));
        }
    }

    /// Fills `index_scratch` with `count` sequential indices and draws them in chunks.
    fn draw_sequential(
        &mut self,
        primitive: PrimitiveMode,
        first: i32,
        count: usize,
        instance_count: u32,
    ) {
        let chunk = self.draw_chunk_verts();
        if count <= chunk {
            self.fill_index_scratch(first as u32, count);
            self.draw_scratch_indices(primitive, 0, instance_count, true);
            return;
        }
        // Stream one chunk of sequential indices at a time, so a huge `drawArrays` never
        // stages its whole index list. A fan or loop cannot stream, so it is bounded first.
        if matches!(primitive, PrimitiveMode::TriangleFan | PrimitiveMode::LineLoop)
            && !self.draw_whole_within_budget(count)
        {
            return;
        }
        let base = first as u32;
        for instance in 0..instance_count {
            let mut off = 0;
            while let Some((start, end)) = next_draw_chunk(primitive, count, chunk, &mut off) {
                self.fill_index_scratch(base.wrapping_add(start as u32), end - start);
                self.draw_scratch_indices(primitive, instance, 1, true);
            }
        }
    }

    /// Draws the indices staged in `index_scratch` in chunks, then returns them to the pool.
    fn draw_scratch_indices(
        &mut self,
        primitive: PrimitiveMode,
        base_instance: u32,
        instance_count: u32,
        sequential: bool,
    ) {
        let indices = std::mem::take(&mut self.index_scratch);
        let dedup_key = if sequential {
            None
        } else {
            self.index_scratch_source.map(|source| IndexSlice {
                source,
                start: 0,
                end: indices.len(),
            })
        };
        self.draw_chunked(
            primitive,
            &indices,
            base_instance,
            instance_count,
            sequential,
            dedup_key,
        );
        self.recycle_index_scratch(indices);
    }

    /// Streams one draw through `draw_indices` in cache-sized chunks.
    fn draw_chunked(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        instance_count: u32,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        let chunk = self.draw_chunk_verts();
        if indices.len() > chunk {
            for instance in 0..instance_count {
                let base = base_instance.wrapping_add(instance);
                self.draw_instance_chunks(primitive, indices, base, chunk, sequential, dedup_key);
            }
            return;
        }
        // Whole-index instances pack into one vertex batch up to `chunk` vertices.
        let inst_step = (chunk / indices.len().max(1)).max(1) as u32;
        let mut done = 0u32;
        while done < instance_count {
            let group = inst_step.min(instance_count - done);
            self.draw_indices(
                primitive,
                indices,
                base_instance.wrapping_add(done),
                group,
                sequential,
                dedup_key,
            );
            done += group;
        }
    }

    /// Streams one instance's `indices` through `draw_indices` in bounded chunks.
    fn draw_instance_chunks(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        chunk: usize,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        // A fan, a loop, or a budget below one strip pair cannot stream without breaking
        // topology, so those draws are bounded as a single pass.
        let streamable = match primitive {
            PrimitiveMode::TriangleFan | PrimitiveMode::LineLoop => false,
            PrimitiveMode::TriangleStrip => chunk >= 4,
            _ => true,
        };
        if !streamable {
            self.draw_unstreamed(primitive, indices, base_instance, sequential, dedup_key);
            return;
        }
        let mut off = 0;
        while let Some((start, end)) = next_draw_chunk(primitive, indices.len(), chunk, &mut off) {
            let chunk_key = dedup_key.map(|key| IndexSlice { start, end, ..key });
            self.draw_indices(
                primitive,
                &indices[start..end],
                base_instance,
                1,
                sequential,
                chunk_key,
            );
        }
    }

    /// Keeps a reused scratch allocation unless a one-off draw grew it past the retain cap.
    fn recycle_index_scratch(&mut self, indices: Vec<u32>) {
        if indices.capacity().saturating_mul(size_of::<u32>()) <= MAX_RETAINED_SCRATCH_BYTES {
            self.index_scratch = indices;
        } else {
            self.index_scratch_source = None;
        }
    }

    /// Advances the dedup stamp generation, clearing both stamp tables only on wrap.
    fn next_dedup_gen(&mut self) -> u32 {
        let gen = self.dedup_gen.wrapping_add(1);
        if gen == 0 {
            self.remap_stamp.fill(0);
            self.dedup_stamp.fill(0);
            self.dedup_gen = 1;
        } else {
            self.dedup_gen = gen;
        }
        self.dedup_gen
    }

    /// Exact index-slice equality with 16-byte vector compares, replacing the byte-wise memcmp.
    fn indices_match(a: &[u32], b: &[u32]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let (a_quads, a_rem) = a.as_chunks::<4>();
        let (b_quads, b_rem) = b.as_chunks::<4>();
        for (left, right) in a_quads.iter().zip(b_quads.iter()) {
            if left != right {
                return false;
            }
        }
        match (a_rem, b_rem) {
            ([], []) => true,
            ([a0], [b0]) => a0 == b0,
            ([a0, a1], [b0, b1]) => a0 == b0 && a1 == b1,
            ([a0, a1, a2], [b0, b1, b2]) => a0 == b0 && a1 == b1 && a2 == b2,
            _ => false,
        }
    }

    /// Maps this draw's indices onto unique vertices so a shared mesh shades each one once.
    /// `None` means the direct path, which shades every index occurrence.
    #[inline(never)]
    fn build_dedup(&mut self, indices: &[u32], key: Option<IndexSlice>) -> Option<Dedup> {
        if indices.len() < 32 {
            return None;
        }
        if self.dedup_cache_valid {
            let same_key = key.is_some_and(|key| self.dedup_cache_key == Some(key));
            let same_indices = same_key && self.dedup_cached_indices.len() == indices.len();
            let matched = same_indices || {
                #[cfg(test)]
                {
                    self.index_matches += 1;
                }
                Self::indices_match(self.dedup_cached_indices.as_slice(), indices)
            };
            if matched {
                if key.is_some() {
                    self.dedup_cache_key = key;
                }
                return Some(Dedup::Dense);
            }
        }
        let first = indices.first().copied().unwrap_or(0);
        let mut min_idx = u32::MAX;
        let mut max_idx = 0u32;
        let mut sequential = true;
        for (position, &index) in indices.iter().enumerate() {
            min_idx = min_idx.min(index);
            max_idx = max_idx.max(index);
            sequential &= index == first.wrapping_add(position as u32);
        }
        // Sequential indices come from `drawArrays`, which shares no vertex to reuse.
        if sequential {
            return None;
        }
        let span = ((max_idx.wrapping_sub(min_idx)) as usize).saturating_add(1);
        if span < indices.len() && span <= 65_536 {
            self.dedup_cache_valid = false;
            self.dedup_cache_key = None;
            if self.remap.len() < span {
                self.remap.resize(span, u32::MAX);
            }
            if self.remap_stamp.len() < span {
                self.remap_stamp.resize(span, 0);
            }
            let gen = self.next_dedup_gen();
            let stamps = self.remap_stamp.get_mut(..span)?;
            let remap = self.remap.get_mut(..span)?;
            self.used_verts.clear();
            self.dedup_remapped.clear();
            self.dedup_remapped.reserve(indices.len());
            let used = &mut self.used_verts;
            let remapped = &mut self.dedup_remapped;
            let max_slot = span.saturating_sub(1);
            for &index in indices {
                // `min_idx` and `max_idx` bound every slot in `0..span`.
                let slot = ((index.wrapping_sub(min_idx)) as usize).min(max_slot);
                let Some(stamp) = stamps.get_mut(slot) else { return None };
                if *stamp != gen {
                    *stamp = gen;
                    let Some(dst) = remap.get_mut(slot) else { return None };
                    *dst = used.len() as u32;
                    used.push(index);
                }
                let Some(&mapped) = remap.get(slot) else { return None };
                remapped.push(mapped);
            }
            if indices.len() <= MAX_DEDUP_CACHE_INDICES {
                self.dedup_cached_indices.clear();
                self.dedup_cached_indices.extend_from_slice(indices);
                self.dedup_cache_valid = true;
                self.dedup_cache_key = key;
            } else {
                self.dedup_cached_indices.clear();
                self.dedup_cache_key = None;
            }
            return Some(Dedup::Dense);
        }
        self.dedup_cache_valid = false;
        self.dedup_cached_indices.clear();
        self.dedup_cache_key = None;
        self.dedup_sparse(indices)
    }

    /// Dedups a high-span index list through a reusable open-addressed table, so a chunk of a
    /// 300k-index mesh still shades each shared vertex once instead of once per triangle.
    #[inline(never)]
    fn dedup_sparse(&mut self, indices: &[u32]) -> Option<Dedup> {
        let table = (indices.len() * 2).next_power_of_two().clamp(64, 65_536);
        let mask = table.saturating_sub(1);
        if self.dedup_keys.len() < table {
            self.dedup_keys.resize(table, u32::MAX);
            self.dedup_vals.resize(table, u32::MAX);
            self.dedup_stamp.resize(table, 0);
        }
        let gen = self.next_dedup_gen();
        let keys = self.dedup_keys.get_mut(..table)?;
        let vals = self.dedup_vals.get_mut(..table)?;
        let stamps = self.dedup_stamp.get_mut(..table)?;
        self.dedup_remapped.clear();
        self.used_verts.clear();
        self.dedup_remapped.reserve(indices.len());
        let remapped = &mut self.dedup_remapped;
        let used = &mut self.used_verts;
        for &index in indices {
            // `u32::MAX` is the empty marker, so an out-of-range index is never shared.
            if index == u32::MAX {
                remapped.push(used.len() as u32);
                used.push(index);
                continue;
            }
            let start = (index.wrapping_mul(0x9E37_79B1) as usize) & mask;
            let mut inserted = false;
            for probe in 0..table {
                let slot = start.wrapping_add(probe) & mask;
                let occupied = stamps.get(slot) == Some(&gen);
                if occupied && keys.get(slot) == Some(&index) {
                    remapped.push(vals.get(slot).copied().unwrap_or(0));
                    inserted = true;
                    break;
                }
                if !occupied {
                    let unique = used.len() as u32;
                    if let Some(stamp) = stamps.get_mut(slot) {
                        *stamp = gen;
                    }
                    if let Some(key) = keys.get_mut(slot) {
                        *key = index;
                    }
                    if let Some(val) = vals.get_mut(slot) {
                        *val = unique;
                    }
                    used.push(index);
                    remapped.push(unique);
                    inserted = true;
                    break;
                }
            }
            // A full table cannot map this index, so the draw keeps the direct path.
            if !inserted {
                return None;
            }
        }
        // Fewer than 10% shared vertices (unshared triangles) makes the table a net loss.
        if used.len() * 10 >= indices.len() * 9 {
            return None;
        }
        Some(Dedup::Sparse)
    }

    /// Copies `group` instances of a dense deduped vertex list at a fixed clip stride.
    #[cfg(test)]
    fn expand_dense_stride<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        indices: &[u32],
        remap: &[u32],
        min_idx: u32,
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        // Draw caps bound the expanded vertex count, so this reservation is exact.
        out.reserve(group.saturating_mul(indices.len()).saturating_mul(STRIDE));
        let last_slot = remap.len().saturating_sub(1);
        for instance in 0..group {
            let base = instance * unique_len;
            for &index in indices {
                // `build_dedup` fills every slot in this draw's span before expansion.
                let slot = ((index.wrapping_sub(min_idx)) as usize).min(last_slot);
                let mapped = remap.get(slot).copied().unwrap_or(0) as usize;
                let start = (base + mapped) * STRIDE;
                if let Some(vertex) = flat.get(start..start + STRIDE) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Dense unique-vertex slot for one index.
    #[cfg(test)]
    #[inline]
    fn dense_vertex_slot(index: u32, min_idx: u32, last_slot: usize, remap: &[u32]) -> usize {
        let slot = ((index.wrapping_sub(min_idx)) as usize).min(last_slot);
        remap.get(slot).copied().unwrap_or(0) as usize
    }

    /// Copies `group` instances of the dense deduped list, dropping rejected triangles.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn expand_dense_stride_culled<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        indices: &[u32],
        remap: &[u32],
        min_idx: u32,
        state: &DrawState,
        height: f32,
        codes: &[u8],
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        let tri_len = (indices.len() / 3) * 3;
        let tri_indices = indices.get(..tri_len).unwrap_or(indices);
        out.reserve(group.saturating_mul(tri_len).saturating_mul(STRIDE));
        let last_slot = remap.len().saturating_sub(1);
        // Whole rows, so every vertex copy is one fixed-size block move rather than a memcpy.
        let (rows, _) = flat.as_chunks::<STRIDE>();
        for instance in 0..group {
            let base = instance * unique_len;
            for tri in tri_indices.chunks_exact(3) {
                let Some(&[i0, i1, i2]) = tri.first_chunk::<3>() else { continue };
                let s0 = base + Self::dense_vertex_slot(i0, min_idx, last_slot, remap);
                let s1 = base + Self::dense_vertex_slot(i1, min_idx, last_slot, remap);
                let s2 = base + Self::dense_vertex_slot(i2, min_idx, last_slot, remap);
                let (Some(v0), Some(v1), Some(v2)) =
                    (rows.get(s0), rows.get(s1), rows.get(s2))
                else {
                    continue;
                };
                let c0 = codes.get(s0).copied().unwrap_or_else(|| clip_outcode_row(v0));
                let c1 = codes.get(s1).copied().unwrap_or_else(|| clip_outcode_row(v1));
                let c2 = codes.get(s2).copied().unwrap_or_else(|| clip_outcode_row(v2));
                if triangle_rejected_codes(
                    state,
                    height,
                    flat,
                    s0 * STRIDE,
                    s1 * STRIDE,
                    s2 * STRIDE,
                    c0,
                    c1,
                    c2,
                ) {
                    continue;
                }
                out.extend_from_slice(v0);
                out.extend_from_slice(v1);
                out.extend_from_slice(v2);
            }
        }
    }

    /// Copies `group` instances of the deduped vertex list into `clip_verts`, following `slots`.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn expand_dense_vertices(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        stride: usize,
        unique_len: usize,
        group: usize,
        indices: &[u32],
        remap: &[u32],
        min_idx: u32,
        cull: TriangleCull<'_>,
        outcodes: Option<&[u8]>,
    ) {
        if stride == 0 || group == 0 || unique_len == 0 || indices.is_empty() || remap.is_empty() {
            return;
        }
        if matches!(cull, TriangleCull::RejectAll) {
            return;
        }
        if let TriangleCull::Test { state, height } = cull {
            let needed = group.saturating_mul(unique_len);
            let fallback;
            let codes: &[u8] = match outcodes {
                Some(codes) if codes.len() >= needed => codes,
                _ => {
                    let mut built = vec![0u8; needed];
                    for instance in 0..group {
                        let base = instance * unique_len;
                        let end = base.saturating_add(unique_len);
                        if let Some(dst) = built.get_mut(base..end) {
                            fill_vertex_outcodes(unique_verts.flat(), base, stride, dst);
                        }
                    }
                    fallback = built;
                    &fallback
                }
            };
            macro_rules! dense_culled {
                ($($stride:literal),*) => {
                    match stride {
                        $($stride => {
                            Self::expand_dense_stride_culled::<$stride>(
                                clip_verts, unique_verts, unique_len, group, indices, remap,
                                min_idx, state, height, codes,
                            );
                            return;
                        })*
                        _ => {}
                    }
                };
            }
            dense_culled!(5, 6, 7, 8, 9, 10, 11, 12);
            let flat = unique_verts.flat();
            let out = clip_verts.flat_mut();
            let tri_len = (indices.len() / 3) * 3;
            let tri_indices = indices.get(..tri_len).unwrap_or(indices);
            out.reserve(group.saturating_mul(tri_len).saturating_mul(stride));
            let last_slot = remap.len().saturating_sub(1);
            for instance in 0..group {
                let base = instance * unique_len;
                for tri in tri_indices.chunks_exact(3) {
                    let Some(&[i0, i1, i2]) = tri.first_chunk::<3>() else { continue };
                    let m0 = Self::dense_vertex_slot(i0, min_idx, last_slot, remap);
                    let m1 = Self::dense_vertex_slot(i1, min_idx, last_slot, remap);
                    let m2 = Self::dense_vertex_slot(i2, min_idx, last_slot, remap);
                    let s0 = (base + m0) * stride;
                    let s1 = (base + m1) * stride;
                    let s2 = (base + m2) * stride;
                    let Some(v0) = flat.get(s0..s0 + stride) else { continue };
                    let Some(v1) = flat.get(s1..s1 + stride) else { continue };
                    let Some(v2) = flat.get(s2..s2 + stride) else { continue };
                    let c0 = codes.get(base + m0).copied().unwrap_or_else(|| clip_outcode_at(flat, s0));
                    let c1 = codes.get(base + m1).copied().unwrap_or_else(|| clip_outcode_at(flat, s1));
                    let c2 = codes.get(base + m2).copied().unwrap_or_else(|| clip_outcode_at(flat, s2));
                    if triangle_rejected_codes(state, height, flat, s0, s1, s2, c0, c1, c2) {
                        continue;
                    }
                    out.extend_from_slice(v0);
                    out.extend_from_slice(v1);
                    out.extend_from_slice(v2);
                }
            }
            return;
        }
        macro_rules! dense {
            ($($stride:literal),*) => {
                match stride {
                    $($stride => {
                        Self::expand_dense_stride::<$stride>(
                            clip_verts, unique_verts, unique_len, group, indices, remap, min_idx,
                        );
                        return;
                    })*
                    _ => {}
                }
            };
        }
        dense!(5, 6, 7, 8, 9, 10, 11, 12);
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        out.reserve(group.saturating_mul(indices.len()).saturating_mul(stride));
        let last_slot = remap.len().saturating_sub(1);
        for instance in 0..group {
            let base = instance * unique_len;
            for &index in indices {
                let slot = ((index.wrapping_sub(min_idx)) as usize).min(last_slot);
                let mapped = remap.get(slot).copied().unwrap_or(0) as usize;
                let start = (base + mapped) * stride;
                if let Some(vertex) = flat.get(start..start + stride) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Copies `group` instances of a high-span deduped vertex list at a fixed clip stride.
    fn expand_sparse_stride<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        slots: &[u32],
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        // Draw caps bound the expanded vertex count, so this reservation is exact.
        out.reserve(group.saturating_mul(slots.len()).saturating_mul(STRIDE));
        for instance in 0..group {
            let base = instance * unique_len;
            for &slot in slots {
                // `build_dedup` yields slots below `unique_len` and the caps bound the sum.
                let start = (base + slot as usize) * STRIDE;
                if let Some(vertex) = flat.get(start..start + STRIDE) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Copies `group` instances of the sparse deduped list, dropping rejected triangles.
    fn expand_sparse_stride_culled<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        slots: &[u32],
        state: &DrawState,
        height: f32,
        codes: &[u8],
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        let tri_len = (slots.len() / 3) * 3;
        let tri_slots = slots.get(..tri_len).unwrap_or(slots);
        out.reserve(group.saturating_mul(tri_len).saturating_mul(STRIDE));
        // Whole rows, so every vertex copy is one fixed-size block move rather than a memcpy.
        let (rows, _) = flat.as_chunks::<STRIDE>();
        for instance in 0..group {
            let base = instance * unique_len;
            for tri in tri_slots.chunks_exact(3) {
                let Some(&[s0, s1, s2]) = tri.first_chunk::<3>() else { continue };
                let at0 = base + s0 as usize;
                let at1 = base + s1 as usize;
                let at2 = base + s2 as usize;
                let (Some(v0), Some(v1), Some(v2)) =
                    (rows.get(at0), rows.get(at1), rows.get(at2))
                else {
                    continue;
                };
                let c0 = codes.get(at0).copied().unwrap_or_else(|| clip_outcode_row(v0));
                let c1 = codes.get(at1).copied().unwrap_or_else(|| clip_outcode_row(v1));
                let c2 = codes.get(at2).copied().unwrap_or_else(|| clip_outcode_row(v2));
                if triangle_rejected_codes(
                    state,
                    height,
                    flat,
                    at0 * STRIDE,
                    at1 * STRIDE,
                    at2 * STRIDE,
                    c0,
                    c1,
                    c2,
                ) {
                    continue;
                }
                out.extend_from_slice(v0);
                out.extend_from_slice(v1);
                out.extend_from_slice(v2);
            }
        }
    }

    /// Copies `group` instances of the high-span deduped vertex list into `clip_verts`.
    #[inline(never)]
    fn expand_sparse_vertices(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        stride: usize,
        unique_len: usize,
        group: usize,
        slots: &[u32],
        cull: TriangleCull<'_>,
        outcodes: Option<&[u8]>,
    ) {
        if stride == 0 || group == 0 || unique_len == 0 || slots.is_empty() {
            return;
        }
        if matches!(cull, TriangleCull::RejectAll) {
            return;
        }
        if let TriangleCull::Test { state, height } = cull {
            let needed = group.saturating_mul(unique_len);
            let fallback;
            let codes: &[u8] = match outcodes {
                Some(codes) if codes.len() >= needed => codes,
                _ => {
                    let mut built = vec![0u8; needed];
                    for instance in 0..group {
                        let base = instance * unique_len;
                        let end = base.saturating_add(unique_len);
                        if let Some(dst) = built.get_mut(base..end) {
                            fill_vertex_outcodes(unique_verts.flat(), base, stride, dst);
                        }
                    }
                    fallback = built;
                    &fallback
                }
            };
            macro_rules! sparse_culled {
                ($($stride:literal),*) => {
                    match stride {
                        $($stride => {
                            Self::expand_sparse_stride_culled::<$stride>(
                                clip_verts, unique_verts, unique_len, group, slots, state, height,
                                codes,
                            );
                            return;
                        })*
                        _ => {}
                    }
                };
            }
            sparse_culled!(5, 6, 7, 8, 9, 10, 11, 12);
            let flat = unique_verts.flat();
            let out = clip_verts.flat_mut();
            let tri_len = (slots.len() / 3) * 3;
            let tri_slots = slots.get(..tri_len).unwrap_or(slots);
            out.reserve(group.saturating_mul(tri_len).saturating_mul(stride));
            for instance in 0..group {
                let base = instance * unique_len;
                for tri in tri_slots.chunks_exact(3) {
                    let Some(&[s0, s1, s2]) = tri.first_chunk::<3>() else { continue };
                    let at0 = (base + s0 as usize) * stride;
                    let at1 = (base + s1 as usize) * stride;
                    let at2 = (base + s2 as usize) * stride;
                    let Some(v0) = flat.get(at0..at0 + stride) else { continue };
                    let Some(v1) = flat.get(at1..at1 + stride) else { continue };
                    let Some(v2) = flat.get(at2..at2 + stride) else { continue };
                    let c0 = codes
                        .get(base + s0 as usize)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, at0));
                    let c1 = codes
                        .get(base + s1 as usize)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, at1));
                    let c2 = codes
                        .get(base + s2 as usize)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, at2));
                    if triangle_rejected_codes(state, height, flat, at0, at1, at2, c0, c1, c2) {
                        continue;
                    }
                    out.extend_from_slice(v0);
                    out.extend_from_slice(v1);
                    out.extend_from_slice(v2);
                }
            }
            return;
        }
        macro_rules! sparse {
            ($($stride:literal),*) => {
                match stride {
                    $($stride => {
                        Self::expand_sparse_stride::<$stride>(
                            clip_verts, unique_verts, unique_len, group, slots,
                        );
                        return;
                    })*
                    _ => {}
                }
            };
        }
        sparse!(5, 6, 7, 8, 9, 10, 11, 12);
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        out.reserve(group.saturating_mul(slots.len()).saturating_mul(stride));
        for instance in 0..group {
            let base = instance * unique_len;
            for &slot in slots {
                let start = (base + slot as usize) * stride;
                if let Some(vertex) = flat.get(start..start + stride) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Identity of a draw's vertex stream and VAO layout, cheap enough to check before
    /// hashing indices and uniforms.
    fn clip_probe_id(
        bound_vao: u32,
        vao: &VertexArray,
        primitive: PrimitiveMode,
        index_len: usize,
        base_instance: u32,
        first_index: u32,
        sequential: bool,
    ) -> u64 {
        let mut id = FNV_OFFSET_BASIS;
        id = (id ^ bound_vao as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ primitive as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ base_instance as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ index_len as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ first_index as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ u64::from(sequential)).wrapping_mul(FNV_PRIME);
        id = (id ^ vao.element_buffer as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ vao.layout_gen).wrapping_mul(FNV_PRIME);
        for attrib in &vao.attribs {
            if attrib.enabled {
                id = (id ^ attrib.buffer as u64).wrapping_mul(FNV_PRIME);
            }
        }
        id
    }

    /// Buffer-version fingerprint of a draw's vertex stream.
    fn clip_probe_sig(vao: &VertexArray, buffers: &IdMap<BufferObject>) -> u64 {
        let mut sig = FNV_OFFSET_BASIS;
        let element_version = if vao.element_buffer == 0 {
            0
        } else {
            buffers.get(&vao.element_buffer).map_or(0, |buffer| buffer.version)
        };
        sig = (sig ^ element_version).wrapping_mul(FNV_PRIME);
        for attrib in &vao.attribs {
            if !attrib.enabled {
                continue;
            }
            let version = if attrib.buffer == 0 {
                0
            } else {
                buffers.get(&attrib.buffer).map_or(0, |buffer| buffer.version)
            };
            sig = (sig ^ version).wrapping_mul(FNV_PRIME);
        }
        sig
    }

    /// 128-bit `StaticClipCache` key over every input that determines a draw's vertex
    /// output, or `None` when the draw must shade. Textures, instancing, and oversized
    /// streams stay on the direct path, and consecutive buffer rewrites stop caching.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn clip_cache_key(
        &mut self,
        pid: u32,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        instance_count: u32,
        varying_slots: usize,
        sequential: bool,
        indices_gen: Option<u64>,
    ) -> Option<u128> {
        if instance_count != 1 || self.max_memory_bytes < CLIP_CACHE_MAX_BYTES {
            return None;
        }
        let stride = CLIP_HEADER_FLOATS + varying_slots.min(MAX_VARYING_SLOTS);
        let clip_bytes =
            indices.len().saturating_mul(stride).saturating_mul(size_of::<f32>());
        if clip_bytes > CLIP_CACHE_MAX_ENTRY_BYTES {
            return None;
        }
        let link_gen = self.program_link_gen;
        let buf_gen = self.next_buffer_version;
        let program = self.programs.get_mut(&pid)?;
        if !program.vs_sampler_slots.is_empty() {
            return None;
        }
        let vao = self.vaos.get(&self.bound_vao)?;
        let first_index = indices.first().copied().unwrap_or(0);
        let probe_id = Self::clip_probe_id(
            self.bound_vao,
            vao,
            primitive,
            indices.len(),
            base_instance,
            first_index,
            sequential,
        );
        let allow = if program.clip_probe_valid && program.clip_probe_id == probe_id {
            if program.clip_probe_buf_gen == buf_gen {
                program.clip_probe_changed = false;
                true
            } else {
                let probe_sig = Self::clip_probe_sig(vao, &self.buffers);
                program.clip_probe_buf_gen = buf_gen;
                if program.clip_probe_sig == probe_sig {
                    program.clip_probe_changed = false;
                    true
                } else {
                    program.clip_probe_sig = probe_sig;
                    let allow = !program.clip_probe_changed;
                    program.clip_probe_changed = true;
                    allow
                }
            }
        } else {
            let probe_sig = Self::clip_probe_sig(vao, &self.buffers);
            program.clip_probe_valid = true;
            program.clip_probe_id = probe_id;
            program.clip_probe_sig = probe_sig;
            program.clip_probe_buf_gen = buf_gen;
            program.clip_probe_changed = false;
            true
        };
        if !allow {
            return None;
        }
        let probe_sig = program.clip_probe_sig;
        if let Some(gen) = indices_gen {
            if program.clip_key_valid
                && program.clip_key_probe_id == probe_id
                && program.clip_key_probe_sig == probe_sig
                && program.clip_key_uniform_gen == program.uniform_gen
                && program.clip_key_link_gen == link_gen
                && program.clip_key_indices_gen == gen
            {
                return Some(program.clip_key);
            }
        }
        let mut key = ClipKey::new();
        key.write_u32(pid);
        key.write_u64(link_gen);
        key.write_u64(program.uniform_gen);
        key.write_u64(stride as u64);
        key.write_u32(primitive as u32);
        key.write_u32(base_instance);
        // A sequential draw's indices are `first..first + len`, so two writes identify them.
        if sequential {
            key.write_u64(SEQ_INDICES_TAG);
            key.write_u32(first_index);
            key.write_u32(indices.len() as u32);
        } else {
            // The resolved indices already encode mode, first, count, and index type/offset.
            key.write_u32s(indices);
        }
        // The synced stage uniforms already include every UBO the VS reads.
        key.write_f32s(&program.vs_uniforms);
        for attrib in &vao.attribs {
            if attrib.enabled {
                key.write_u64(1);
                let size_ty = (attrib.size as u32 as u64) | ((attrib.ty as u64) << 32);
                key.write_u64(size_ty);
                let flags_stride = u64::from(attrib.normalized)
                    | (u64::from(attrib.integer) << 1)
                    | ((attrib.stride as u32 as u64) << 32);
                key.write_u64(flags_stride);
                key.write_u64(attrib.offset as u64);
                let divisor_buffer =
                    attrib.divisor as u64 | ((attrib.buffer as u64) << 32);
                key.write_u64(divisor_buffer);
                let version = if attrib.buffer == 0 {
                    0
                } else {
                    self.buffers.get(&attrib.buffer).map_or(0, |buffer| buffer.version)
                };
                key.write_u64(version);
            } else {
                key.write_u64(0);
                let lo = attrib.generic[0].to_bits() as u64
                    | ((attrib.generic[1].to_bits() as u64) << 32);
                let hi = attrib.generic[2].to_bits() as u64
                    | ((attrib.generic[3].to_bits() as u64) << 32);
                key.write_u64(lo);
                key.write_u64(hi);
            }
        }
        key.write_u32(vao.element_buffer);
        let element_version = if vao.element_buffer == 0 {
            0
        } else {
            self.buffers.get(&vao.element_buffer).map_or(0, |b| b.version)
        };
        key.write_u64(element_version);
        let key = key.finish();
        if let Some(gen) = indices_gen {
            program.clip_key_valid = true;
            program.clip_key = key;
            program.clip_key_probe_id = probe_id;
            program.clip_key_probe_sig = probe_sig;
            program.clip_key_uniform_gen = program.uniform_gen;
            program.clip_key_link_gen = link_gen;
            program.clip_key_indices_gen = gen;
        } else {
            program.clip_key_valid = false;
        }
        Some(key)
    }

    /// Selects the fragment specialization for the current `fs_uniforms`, compiling and caching
    /// one on a miss. `None` draws the unspecialized stage, which is also the answer once the
    /// cache is full so a varying uniform never recompiles per draw.
    #[inline(never)]
    fn select_fs_variant(&mut self, pid: u32) -> Option<usize> {
        // Helpers below keep the large stage structs on the heap rather than this frame.
        // (See `build_specialized_variant`.)
        // `branch_uniform_slots` reports at most this many slots, so the key fits on the stack.
        const MAX_FS_SPEC_SLOTS: usize = 8;
        let program = self.programs.get(&pid)?;
        if program.fs_branch_slots.is_empty() {
            return None;
        }
        let mut key = [0u32; MAX_FS_SPEC_SLOTS];
        for (entry, &slot) in key.iter_mut().zip(program.fs_branch_slots.iter()) {
            *entry =
                program.fs_uniforms.get(slot as usize).copied().unwrap_or(0.0).to_bits();
        }
        let key = &key[..program.fs_branch_slots.len()];
        if let Some(index) = program.fs_spec_cache.iter().position(|v| v.key.as_ref() == key) {
            return Some(index);
        }
        if program.fs_spec_cache.len() >= MAX_FS_SPEC_VARIANTS {
            return None;
        }
        let source = program.fs_spec_source.as_deref()?;
        let base = program.compiled.as_ref()?;
        let known: Vec<(u32, f32)> = program
            .fs_branch_slots
            .iter()
            .zip(key)
            .map(|(&slot, &bits)| (slot, f32::from_bits(bits)))
            .collect();
        let (specialized, fast_kernel) =
            Self::build_specialized_variant(source, &known, base)?;
        let variant = FsSpecVariant {
            key: key.to_vec().into_boxed_slice(),
            program: specialized,
            fast_kernel,
        };
        let old = program_bytes(program);
        let (index, new) = {
            let program = self.programs.get_mut(&pid)?;
            program.fs_spec_cache.push(variant);
            let new = program_bytes(program);
            // Price the variant against the live budget; a context that cannot afford it keeps
            // the unspecialized stage rather than overshooting `max_memory_bytes`.
            if self.memory_bytes.saturating_sub(old).saturating_add(new) > self.max_memory_bytes
            {
                program.fs_spec_cache.pop();
                return None;
            }
            (program.fs_spec_cache.len() - 1, new)
        };
        self.adjust_memory(old, new);
        Some(index)
    }

    /// Specializes the fragment stage and recognizes its kernel into boxed heap values.
    #[inline(never)]
    fn build_specialized_variant(
        source: &RawShader,
        known: &[(u32, f32)],
        base: &CompiledProgram,
    ) -> Option<(Box<CompiledProgram>, Option<Box<NativeFragKernel>>)> {
        let fs = opt::specialize_uniforms(source, known).ok()?;
        let mut specialized = Box::new(CompiledProgram {
            fs,
            vs: base.vs.clone(),
            attributes: base.attributes.clone(),
            uniforms: base.uniforms.clone(),
            varyings: base.varyings.clone(),
            total_varying_slots: base.total_varying_slots,
            vs_uniform_f32s: base.vs_uniform_f32s,
            fs_uniform_f32s: base.fs_uniform_f32s,
            flat_varying_mask: base.flat_varying_mask,
        });
        // `link_program` recognizes before compaction, so a kernel still sees the wide op stream.
        let fast_kernel = boxed_fast_kernel(&specialized);
        specialized.fs.compact_for_program();
        Some((specialized, fast_kernel))
    }

    /// Builds one stage's bound sampler set on the heap, or `None` when it reads no samplers.
    #[inline(never)]
    fn build_sampler_set<'a>(
        sources: &SamplerSources<'a>,
        slots: &[u8],
        targets: &[TextureTarget],
        units: &[u32; MAX_SAMPLERS],
    ) -> Option<Box<BoundSamplers<'a>>> {
        if slots.is_empty() {
            return None;
        }
        let mut set = Box::new(BoundSamplers::new());
        sources.bind_stage(slots, targets, units, &mut set);
        Some(set)
    }

    /// Dirty bits of `fbo_id` whose attached textures the program's samplers read.
    fn dirty_sampler_mask_for_fbo(&self, fbo_id: u32, pid: u32) -> u8 {
        let Some(fbo) = self.framebuffers.get(&fbo_id) else { return 0 };
        if fbo.fbo_dirty_mask == 0 {
            return 0;
        }
        let Some(program) = self.programs.get(&pid) else { return 0 };
        if program.vs_sampler_slots.is_empty() && program.fs_sampler_slots.is_empty() {
            return 0;
        }
        let sources = SamplerSources {
            textures: &self.textures,
            samplers: &self.samplers,
            bound_2d: &self.bound_textures,
            bound_array: &self.bound_textures_array,
            bound_3d: &self.bound_textures_3d,
            bound_sampler: &self.bound_samplers,
            nearest_mips: self.quality.bilinear_mipmaps,
            webgl2: self.api == GlApi::WebGl2,
        };
        let mut mask = 0u8;
        for (slots, targets, units) in [
            (&program.vs_sampler_slots, &program.vs_sampler_targets, &program.vs_sampler_units),
            (&program.fs_sampler_slots, &program.fs_sampler_targets, &program.fs_sampler_units),
        ] {
            for (index, &slot) in slots.iter().enumerate() {
                let Some(&unit_value) = units.get(slot as usize) else { continue };
                let unit = unit_value as usize;
                if unit >= MAX_SAMPLERS {
                    continue;
                }
                let target = targets.get(index).copied().unwrap_or(TextureTarget::Tex2D);
                let texture_id = sources.binding(target, unit);
                if texture_id != 0 {
                    mask |= Self::dirty_attachment_mask_for_texture(fbo, texture_id);
                    if mask == fbo.fbo_dirty_mask {
                        return mask;
                    }
                }
            }
        }
        mask
    }

    /// Syncs the dirty attachments of every FBO whose textures this draw's stages sample.
    #[inline(never)]
    fn sync_fbo_sampler_dependencies(&mut self, pid: u32) {
        if self.dirty_fbos.is_empty() {
            return;
        }
        let mut index = 0;
        while index < self.dirty_fbos.len() {
            let fbo_id = self.dirty_fbos[index];
            let mask = self.dirty_sampler_mask_for_fbo(fbo_id, pid);
            if mask != 0 {
                let before_len = self.dirty_fbos.len();
                self.sync_fbo_mask(fbo_id, mask);
                if self.dirty_fbos.len() == before_len {
                    index += 1;
                }
            } else {
                index += 1;
            }
        }
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn draw_indices(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        instance_count: u32,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        if self.lost() {
            return;
        }
        let Some(pid) = self.current_program else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let (has_fs_branch, needs_ubo_sync, has_samplers) = {
            let Some(program) = self.programs.get(&pid) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if !program.linked || program.compiled.is_none() {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            (
                !program.fs_branch_slots.is_empty(),
                program.slab.block_count() != 0
                    && program.ubo_sync_generation != self.ubo_generation,
                !program.fs_sampler_slots.is_empty() || !program.vs_sampler_slots.is_empty(),
            )
        };
        let batched = instance_count > 1
            && matches!(
                primitive,
                PrimitiveMode::Triangles | PrimitiveMode::Lines | PrimitiveMode::Points
            );
        let valid_len = match primitive {
            PrimitiveMode::Triangles => (indices.len() / 3) * 3,
            PrimitiveMode::Lines => (indices.len() / 2) * 2,
            _ => indices.len(),
        };
        if batched && valid_len == 0 {
            return;
        }
        // Trailing vertices that complete no primitive stay out of the shared batch.
        let indices: &[u32] = if batched {
            indices.get(..valid_len).unwrap_or(indices)
        } else {
            indices
        };
        let dedup_key = dedup_key.map(|key| IndexSlice {
            end: key.start + indices.len(),
            ..key
        });
        let dedup = if sequential {
            None
        } else {
            self.build_dedup(indices, dedup_key)
        };
        let indices_gen = if sequential {
            Some(0)
        } else if matches!(dedup, Some(Dedup::Dense)) && self.dedup_cache_valid {
            Some(u64::from(self.dedup_gen))
        } else {
            None
        };
        SYNC_UNIFORM_BLOCKS[usize::from(needs_ubo_sync)](self, pid);
        // Constant uniform gates are specialized once per distinct value set, so the draw below
        // runs the folded fragment stage without recompiling.
        let fs_variant = SELECT_FS_VARIANT[usize::from(has_fs_branch)](self, pid);
        let draw_fbo = self.bound_draw_fbo;
        if !self.dirty_fbos.is_empty() && has_samplers {
            self.sync_fbo_sampler_dependencies(pid);
        }
        self.refresh_draw_state();
        let draw_height = if draw_fbo == 0 {
            self.default_target.height
        } else {
            self.framebuffers.get(&draw_fbo).map_or(0, |fbo| fbo.target.height)
        };
        let (varying_slots, uniform_gen, cache_stable) = {
            let Some(program) = self.programs.get(&pid) else { return };
            let Some(compiled) = program.compiled.as_deref() else { return };
            let uniform_gen = program.uniform_gen;
            (
                compiled.total_varying_slots as usize,
                uniform_gen,
                program.clip_cache_gen == u64::MAX || program.clip_cache_gen == uniform_gen,
            )
        };
        // A static draw's vertex output is reused verbatim when nothing it reads changed.
        // A uniform change makes every cached entry for this program unreachable, so skip
        // hashing and copying the stream while the draw's uniforms animate.
        let want_cache_key = cache_stable && instance_count == 1;
        let cache_key = CLIP_CACHE_KEY[usize::from(want_cache_key)](
            self,
            pid,
            primitive,
            indices,
            base_instance,
            instance_count,
            varying_slots,
            sequential,
            indices_gen,
        );
        let mut cache_hit = false;
        let mut cached_stream = None;
        if let Some(key) = cache_key {
            if let Some(index) = self.clip_cache.position(key) {
                let entry = &self.clip_cache.entries[index];
                debug_assert_eq!(entry.stride, CLIP_HEADER_FLOATS + varying_slots);
                debug_assert_eq!(entry.indices.len(), indices.len());
                let fast_raw = primitive != PrimitiveMode::Triangles
                    || entry.stride < CLIP_HEADER_FLOATS
                    || draw_height == 0
                    || ((entry.clip.len() / entry.stride) % 3 == 0
                        && !entry.frustum_reject
                        && self.draw_state.cull_mode == CullMode::None
                        && self.draw_state.viewport.w > 0
                        && self.draw_state.viewport.h > 0);
                if fast_raw {
                    cached_stream = Some((index, CachedClipStream::Raw));
                } else {
                    let (index, stream, changed) =
                        self.clip_cache.prepare_culled(index, &self.draw_state, draw_height);
                    if changed {
                        mirror_culled_scratch(
                            &mut self.clip_verts,
                            &self.clip_cache.entries[index],
                            stream,
                            varying_slots,
                        );
                    }
                    cached_stream = Some((index, stream));
                }
                cache_hit = true;
            }
        }
        #[cfg(test)]
        if cache_hit {
            self.clip_cache_hits += 1;
        }
        let Some(program) = self.programs.get(&pid) else { return };
        let Some(compiled) = program.compiled.as_deref() else { return };
        // Each stage reads its own slots, so a vertex and a fragment sampler on slot 0 stay
        // separate bindings instead of overwriting one shared slot.
        let sources = SamplerSources {
            textures: &self.textures,
            samplers: &self.samplers,
            bound_2d: &self.bound_textures,
            bound_array: &self.bound_textures_array,
            bound_3d: &self.bound_textures_3d,
            bound_sampler: &self.bound_samplers,
            nearest_mips: self.quality.bilinear_mipmaps,
            webgl2: self.api == GlApi::WebGl2,
        };
        let fs_samplers = if program.fs_sampler_slots.is_empty() {
            None
        } else {
            Self::build_sampler_set(
                &sources,
                &program.fs_sampler_slots,
                &program.fs_sampler_targets,
                &program.fs_sampler_units,
            )
        };
        let vs_samplers = if program.vs_sampler_slots.is_empty() {
            None
        } else {
            Self::build_sampler_set(
                &sources,
                &program.vs_sampler_slots,
                &program.vs_sampler_targets,
                &program.vs_sampler_units,
            )
        };
        let fs_sampler_set: &BoundSamplers<'_> = fs_samplers.as_deref().unwrap_or(&NO_SAMPLERS);
        let vs_sampler_set: &BoundSamplers<'_> = vs_samplers.as_deref().unwrap_or(&NO_SAMPLERS);
        let total_slots = vert_out::VARYING_BASE as usize + varying_slots;
        let vao = self.vaos.get(&self.bound_vao).unwrap_or(&EMPTY_VAO);
        let layout_key = AttributeLayoutKey {
            program: pid,
            link_gen: self.program_link_gen,
            vao: self.bound_vao,
            vao_layout_gen: vao.layout_gen,
        };
        let mut inst_attr_mask = 0u64;
        if !cache_hit {
            if self.attribute_layout_key == Some(layout_key) {
                inst_attr_mask = self.attribute_inst_mask;
            } else {
                self.active_locs.clear();
                // A `divisor > 0` attribute holds the same value for every vertex of one instance,
                // so its slots fold once per instance instead of once per vertex lane.
                for attrib in &compiled.attributes {
                    let cols = attribute_columns(attrib.ty);
                    let rows = attrib.ty.scalar_count().checked_div(cols).unwrap_or(0);
                    let base_slot = attrib.location * 4;
                    for col in 0..cols {
                        let slot = base_slot + (col * rows) as u32;
                        let location = attrib.location + col as u32;
                        self.active_locs.push((location, slot));
                        let per_instance = vao
                            .attribs
                            .get(location as usize)
                            .is_some_and(|attrib| attrib.enabled && attrib.divisor > 0);
                        if per_instance {
                            let bit = slot as usize;
                            let count = rows.min(MAX_ATTRIB_SLOTS.saturating_sub(bit));
                            if count > 0 {
                                let bits = if count >= 64 {
                                    u64::MAX
                                } else {
                                    (1u64 << count) - 1
                                };
                                inst_attr_mask |= bits << bit;
                            }
                        }
                    }
                }
                self.attribute_layout_key = Some(layout_key);
                self.attribute_inst_mask = inst_attr_mask;
            }
            if self.vs_outputs.len() != total_slots {
                self.vs_outputs.resize_with(total_slots, Lane16::zero);
            }
            // `init_draw` only fills registers the draw-level ops never write, so consecutive
            // draws of one program with unchanged uniforms can reuse its register file.
            let draw_key = (pid, program.uniform_gen);
            if !program.vs_setup_stable || self.last_vs_draw != draw_key {
                self.vs_vm.init_draw(&compiled.vs, &program.vs_uniforms, vs_sampler_set);
                self.last_vs_draw = draw_key;
            }
            // Fold the vertex stage's uniforms once per draw; a repeat draw reuses the plan,
            // and a stage the kernel declines leaves `None` so the batch runs the VM unchanged.
            match program.vs_fast.as_ref() {
                Some(kernel) => update_vs_plan(
                    &mut self.vs_plan,
                    &mut self.vs_scratch,
                    kernel,
                    &program.vs_uniforms,
                    pid,
                    program.uniform_gen,
                    inst_attr_mask,
                ),
                None => self.vs_plan = None,
            }
        }
        // Triangles, Lines and Points batch whole instances into one raster pass; connected
        // primitives draw per instance so separate instances never join up.
        let group_instances = if batched {
            self.instanced_batch_verts().checked_div(valid_len).unwrap_or(1).max(1) as u32
        } else {
            1
        };
        let mut data_slices: [&[u8]; MAX_VERTEX_ATTRIBS] = [&[]; MAX_VERTEX_ATTRIBS];
        let (vertex_count, instance_attrib_count) = if cache_hit {
            (0, 0)
        } else if self.resolved_attribs_key == Some(layout_key) {
            if !Self::refresh_data_slices(&self.buffers, vao, &self.active_locs, &mut data_slices) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            self.resolved_attribs_counts
        } else {
            let Some(counts) = Self::resolve_active_attribs(
                &self.buffers,
                vao,
                &self.active_locs,
                self.per_vertex_attribs.as_mut(),
                self.per_instance_attribs.as_mut(),
                &mut data_slices,
            ) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            self.resolved_attribs_key = Some(layout_key);
            self.resolved_attribs_counts = counts;
            counts
        };
        let per_vertex = self.per_vertex_attribs.get(..vertex_count).unwrap_or(&[]);
        let per_instance = self.per_instance_attribs.get(..instance_attrib_count).unwrap_or(&[]);
        let inputs: &mut [Lane16; MAX_ATTRIB_SLOTS] = match self.attrib_inputs.as_mut().try_into() {
            Ok(inputs) => inputs,
            Err(_) => return,
        };
        if !cache_hit {
            Self::splat_generic_attribs(per_vertex, inputs);
            Self::splat_generic_attribs(per_instance, inputs);
        }
        // Cache entries store the raw pre-cull stream, so only uncached draws fuse culling.
        let fuse_cull = primitive == PrimitiveMode::Triangles && cache_key.is_none();
        let (draw_program, draw_kernel) = match fs_variant.and_then(|i| program.fs_spec_cache.get(i))
        {
            Some(variant) => (&*variant.program, variant.fast_kernel.as_deref()),
            None => (compiled, program.fast_kernel.as_deref()),
        };
        let mut draw_oom = false;
        let is_default = draw_fbo == 0;
        let state = &self.draw_state;
        if cache_hit {
            // A clip-cache hit replays one static instance from the stored stream.
            let target: &mut RenderTarget = if is_default {
                &mut self.default_target
            } else {
                match self.framebuffers.get_mut(&draw_fbo) {
                    Some(fbo) => &mut fbo.target,
                    None => return,
                }
            };
            let (vertices, stride) = match cached_stream {
                Some((index, stream)) => match self.clip_cache.entries.get(index) {
                    Some(entry) => {
                        let vertices = match stream {
                            CachedClipStream::Raw => entry.clip.as_slice(),
                            CachedClipStream::Culled => {
                                entry.culled.as_deref().unwrap_or(entry.clip.as_slice())
                            }
                        };
                        (vertices, entry.stride)
                    }
                    None => (self.clip_verts.flat(), self.clip_verts.stride()),
                },
                None => (self.clip_verts.flat(), self.clip_verts.stride()),
            };
            self.rasterizer.draw_primitives_cached(
                primitive,
                vertices,
                stride,
                draw_program,
                &program.fs_uniforms,
                fs_sampler_set,
                state,
                target,
                &mut self.fs_vm,
                draw_kernel,
            );
            if self.rasterizer.last_draw_oom() {
                draw_oom = true;
            }
            if is_default {
                self.dirty = true;
            }
        } else {
            let mut done = 0u32;
            while done < instance_count {
                let group = group_instances.min(instance_count - done);
                let first_instance = base_instance.wrapping_add(done);
                self.clip_verts.begin(varying_slots);
                let cull = if fuse_cull {
                    TriangleCull::for_draw(&state, draw_height, self.clip_verts.stride())
                } else {
                    TriangleCull::None
                };
                if dedup.is_some() {
                    // Pack the deduped vertex list across instances so a 24-vertex mesh fills every
                    // lane instead of shading 16 + 8 padded lanes once per instance.
                    self.unique_verts.begin(varying_slots);
                    let collect_outcodes = matches!(cull, TriangleCull::Test { .. });
                    if collect_outcodes {
                        let needed = (group as usize).saturating_mul(self.used_verts.len());
                        if self.unique_outcodes.len() < needed {
                            self.unique_outcodes.resize(needed, 0);
                        }
                    }
                    let outcodes = if collect_outcodes {
                        Some(self.unique_outcodes.as_mut_slice())
                    } else {
                        None
                    };
                    let batches = shade_packed_instances(
                        &mut self.vs_vm,
                        per_vertex,
                        per_instance,
                        &data_slices,
                        &compiled.vs,
                        &program.vs_uniforms,
                        vs_sampler_set,
                        self.vs_plan.as_mut().map(|cache| &mut cache.plan),
                        &self.used_verts,
                        first_instance,
                        group,
                        inputs,
                        &mut self.vs_outputs,
                        varying_slots,
                        &mut self.unique_verts,
                        TriangleCull::None,
                        outcodes,
                    );
                    self.last_vertex_batches = self.last_vertex_batches.wrapping_add(batches);
                    let unique_len = self.used_verts.len();
                    let stride = self.unique_verts.stride();
                    let precomputed =
                        if collect_outcodes { Some(self.unique_outcodes.as_slice()) } else { None };
                    // Both dedup builders leave the per-index slot list in `dedup_remapped`.
                    Self::expand_sparse_vertices(
                        &mut self.clip_verts,
                        &self.unique_verts,
                        stride,
                        unique_len,
                        group as usize,
                        &self.dedup_remapped,
                        cull,
                        precomputed,
                    );
                } else {
                    let shade_cull = match cull {
                        TriangleCull::Test { .. } => cull,
                        _ => TriangleCull::None,
                    };
                    let batches = shade_packed_instances(
                        &mut self.vs_vm,
                        per_vertex,
                        per_instance,
                        &data_slices,
                        &compiled.vs,
                        &program.vs_uniforms,
                        vs_sampler_set,
                        self.vs_plan.as_mut().map(|cache| &mut cache.plan),
                        indices,
                        first_instance,
                        group,
                        inputs,
                        &mut self.vs_outputs,
                        varying_slots,
                        &mut self.clip_verts,
                        shade_cull,
                        None,
                    );
                    self.last_vertex_batches = self.last_vertex_batches.wrapping_add(batches);
                    if matches!(cull, TriangleCull::RejectAll) {
                        self.clip_verts.clear();
                    }
                }
                // Store the raw vertex output before `reject_triangle_verts` trims it, so a hit
                // replays the same pre-cull stream the miss produced.
                if let Some(key) = cache_key {
                    store_clip_cache_entry(
                        &self.clip_verts,
                        &mut self.clip_cache,
                        key,
                        indices,
                    );
                }
                if primitive == PrimitiveMode::Triangles && !fuse_cull {
                    // Rejecting here skips the clip, varying and bin work a culled triangle would
                    // only pay for before the rasterizer dropped it anyway.
                    Self::reject_triangle_verts(&mut self.clip_verts, &state, draw_height);
                }
                let target: &mut RenderTarget = if is_default {
                    &mut self.default_target
                } else {
                    match self.framebuffers.get_mut(&draw_fbo) {
                        Some(fbo) => &mut fbo.target,
                        None => return,
                    }
                };
                let (vertices, stride) = (self.clip_verts.flat(), self.clip_verts.stride());
                self.rasterizer.draw_primitives_cached(
                    primitive,
                    vertices,
                    stride,
                    draw_program,
                    &program.fs_uniforms,
                    fs_sampler_set,
                    state,
                    target,
                    &mut self.fs_vm,
                    draw_kernel,
                );
                if self.rasterizer.last_draw_oom() {
                    draw_oom = true;
                }
                if is_default {
                    self.dirty = true;
                }
                done += group;
            }
        }
        if draw_oom {
            self.set_error(constants::OUT_OF_MEMORY);
        }
        if let Some(program) = self.programs.get_mut(&pid) {
            program.clip_cache_gen = uniform_gen;
        }
        self.trim_draw_scratch(draw_oom);
        self.mark_fbo_draw_dirty(draw_fbo);
    }

    /// Drops triangles that cannot produce a fragment, so no clip, varying or bin work is
    /// spent on them. The tests mirror the rasterizer's, so the pixels are unchanged.
    #[inline(never)]
    fn reject_triangle_verts(clip_verts: &mut ClipVerts, state: &DrawState, height: u32) {
        let stride = clip_verts.stride();
        reject_triangle_flat(clip_verts.flat_mut(), stride, state, height);
    }

    /// Replaces a rejected draw's rasterizer scratch with a fresh capped one.
    #[cold]
    #[inline(never)]
    fn replace_rasterizer(&mut self) {
        // `Rasterizer` exposes no capacity accessor, so rebuild it and restore its state.
        let mut rasterizer = Self::boxed_rasterizer(self.max_memory_bytes);
        rasterizer.set_vrs_2x2(self.quality.vrs_2x2);
        self.rasterizer = rasterizer;
    }

    /// Releases oversized scratch after a one-off draw so it cannot pin memory between frames.
    fn trim_draw_scratch(&mut self, draw_oom: bool) {
        if self.remap.capacity().saturating_mul(size_of::<u32>()) > MAX_RETAINED_SCRATCH_BYTES
            || self.used_verts.capacity().saturating_mul(size_of::<u32>())
                > MAX_RETAINED_SCRATCH_BYTES
            || self.dedup_remapped.capacity().saturating_mul(size_of::<u32>())
                > MAX_RETAINED_SCRATCH_BYTES
        {
            self.dedup_cache_valid = false;
        }
        trim_clip_verts(&mut self.clip_verts);
        trim_clip_verts(&mut self.unique_verts);
        trim_scratch(&mut self.remap);
        trim_scratch(&mut self.remap_stamp);
        trim_scratch(&mut self.used_verts);
        trim_scratch(&mut self.dedup_keys);
        trim_scratch(&mut self.dedup_vals);
        trim_scratch(&mut self.dedup_stamp);
        trim_scratch(&mut self.dedup_remapped);
        trim_scratch(&mut self.dedup_cached_indices);
        if draw_oom {
            self.replace_rasterizer();
        }
    }

    /// `glReadPixels` for every stored format/type, honoring `PACK_*` state.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn read_pixels_typed(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
    ) -> Vec<u8> {
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return Vec::new();
        }
        if self.context_lost {
            return Vec::new();
        }
        if self.check_framebuffer_status(constants::READ_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return Vec::new();
        }
        let id = self.bound_read_fbo;
        // An evicted read target is rebuilt from its attachments before the readback.
        self.ensure_fbo_hydrated(id);
        self.sync_framebuffer(id);
        // `readBuffer(NONE)` disables every read, on the default framebuffer too.
        if self.require_read_plane(id).is_none() {
            return Vec::new();
        }
        if id == 0 && self.display_capped() {
            return match self.read_pixels_scaled(x, y, width, height, format, ty) {
                Ok(bytes) => bytes,
                Err(code) => {
                    self.set_error(code);
                    Vec::new()
                }
            };
        }
        let attachment = if id == 0 {
            0
        } else {
            self.read_plane(id).unwrap_or(0)
        };
        let target = if id == 0 {
            &self.default_target
        } else {
            match self.framebuffers.get(&id) {
                Some(fbo) => &fbo.target,
                None => return Vec::new(),
            }
        };
        // One readback path caps both the unpacked pixel count and the packed layout before
        // allocating, so a tiny PACK_ROW_LENGTH cannot smuggle a huge source read.
        let result = target.read_pixels_typed_capped(
            attachment,
            x,
            y,
            width as u32,
            height as u32,
            format,
            ty,
            self.pack_alignment as u32,
            self.pack_row_length as u32,
            self.pack_skip_pixels as u32,
            self.pack_skip_rows as u32,
            self.max_memory_bytes,
        );
        match result {
            Ok(bytes) => bytes,
            Err(code) => {
                self.set_error(code);
                Vec::new()
            }
        }
    }

    pub fn read_pixels(&mut self, x: i32, y: i32, width: i32, height: i32) -> Vec<u8> {
        self.read_pixels_typed(
            x,
            y,
            width,
            height,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
        )
    }

    /// `readPixels` against a display-capped default buffer: every logical pixel samples the
    /// backing plane, so the result is the requested size instead of a clipped one.
    fn read_pixels_scaled(
        &self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
    ) -> Result<Vec<u8>, u32> {
        // One bounded sample reports the element width, so the logical resample buffer and
        // the packed result are both priced against the budget before either allocates.
        let texel = self
            .default_target
            .read_pixels_typed_capped(
                0,
                0,
                0,
                1,
                1,
                format,
                ty,
                4,
                0,
                0,
                0,
                self.max_memory_bytes,
            )?
            .len();
        let layout = self.pack_layout(width, height, texel)?;
        let logical = (width.max(0) as u64)
            .checked_mul(height.max(0) as u64)
            .and_then(|texels| texels.checked_mul(texel as u64))
            .ok_or(constants::OUT_OF_MEMORY)?;
        if logical > self.max_memory_bytes as u64 {
            return Err(constants::OUT_OF_MEMORY);
        }
        let read = self.backing_read(x, y, width, height);
        let (cols, rows) = (read.backing[2].max(0) as u32, read.backing[3].max(0) as u32);
        let src = self.default_target.read_pixels_typed_capped(
            0,
            read.backing[0],
            read.backing[1],
            cols,
            rows,
            format,
            ty,
            4,
            0,
            0,
            0,
            self.max_memory_bytes,
        )?;
        let tight = self.resample_backing_texels(&src, read, texel);
        self.pack_read_pixels(&tight, &layout, texel)
    }

    /// `PACK_*` row layout for one readback, priced before any buffer is allocated.
    fn pack_layout(&self, width: i32, height: i32, texel: usize) -> Result<PackLayout, u32> {
        let (w, h) = (width.max(0) as usize, height.max(0) as usize);
        let budget = self.max_memory_bytes as u64;
        let texels = (w as u64).checked_mul(h as u64).ok_or(constants::OUT_OF_MEMORY)?;
        if texels.checked_mul(texel as u64).ok_or(constants::OUT_OF_MEMORY)? > budget {
            return Err(constants::OUT_OF_MEMORY);
        }
        let align = (self.pack_alignment as u64).max(1);
        let row_texels =
            if self.pack_row_length > 0 { self.pack_row_length as u64 } else { w as u64 };
        let row_bytes = row_texels.checked_mul(texel as u64).ok_or(constants::OUT_OF_MEMORY)?;
        let stride =
            row_bytes.checked_add(align - 1).ok_or(constants::OUT_OF_MEMORY)? / align * align;
        let rows = (self.pack_skip_rows as u64)
            .checked_add(h as u64)
            .ok_or(constants::OUT_OF_MEMORY)?;
        let total = stride.checked_mul(rows).ok_or(constants::OUT_OF_MEMORY)?;
        let last_col = (self.pack_skip_pixels as u64)
            .checked_add(w as u64)
            .ok_or(constants::OUT_OF_MEMORY)?;
        let last_end = rows
            .checked_sub(1)
            .and_then(|last| last.checked_mul(stride))
            .and_then(|base| {
                last_col.checked_mul(texel as u64).and_then(|end| base.checked_add(end))
            })
            .ok_or(constants::OUT_OF_MEMORY)?;
        if total > budget {
            return Err(constants::OUT_OF_MEMORY);
        }
        if last_end > total {
            return Err(constants::INVALID_VALUE);
        }
        Ok(PackLayout {
            h,
            row_len: w * texel,
            stride: stride as usize,
            total: total as usize,
            skip_rows: self.pack_skip_rows,
            skip_pixels: self.pack_skip_pixels,
        })
    }

    /// Applies the `PACK_*` layout to a tightly packed logical readback.
    fn pack_read_pixels(
        &self,
        tight: &[u8],
        layout: &PackLayout,
        texel: usize,
    ) -> Result<Vec<u8>, u32> {
        if layout.is_tight() {
            return Ok(tight.to_vec());
        }
        let mut out = vec![0u8; layout.total];
        for row in 0..layout.h {
            let from = row * layout.row_len;
            let to = (layout.skip_rows + row) * layout.stride + layout.skip_pixels * texel;
            let Some(sample) = tight.get(from..from + layout.row_len) else { continue };
            if let Some(slot) = out.get_mut(to..to + layout.row_len) {
                slot.copy_from_slice(sample);
            }
        }
        Ok(out)
    }

    #[inline(never)]
    fn sync_uniform_blocks(&mut self, pid: u32) {
        let generation = self.ubo_generation;
        let Some(program) = self.programs.get(&pid) else { return };
        if program.slab.block_count() == 0 || program.ubo_sync_generation == generation {
            return;
        }
        let Some(compiled) = program.compiled.as_ref() else { return };
        let block_count = program.slab.block_count();
        self.vs_block_bases.clear();
        self.vs_block_bases.resize(block_count, u16::MAX);
        self.fs_block_bases.clear();
        self.fs_block_bases.resize(block_count, u16::MAX);
        for uniform in &compiled.uniforms {
            let Some(block) = &uniform.block_name else { continue };
            let block_index = program.slab.block_index(block);
            if block_index == constants::INVALID_INDEX {
                continue;
            }
            let block_index = block_index as usize;
            if let Some(offset) = uniform.vs_offset {
                if let Some(base) = self.vs_block_bases.get_mut(block_index) {
                    *base = (*base).min(offset);
                }
            }
            if let Some(offset) = uniform.fs_offset {
                if let Some(base) = self.fs_block_bases.get_mut(block_index) {
                    *base = (*base).min(offset);
                }
            }
        }
        self.ubo_copies.clear();
        for uniform in &compiled.uniforms {
            let Some(block) = &uniform.block_name else { continue };
            let block_index = program.slab.block_index(block);
            if block_index == constants::INVALID_INDEX {
                continue;
            }
            let block_index = block_index as usize;
            let Some(&binding_point) = program.block_bindings.get(block_index) else {
                continue;
            };
            if binding_point == u32::MAX {
                continue;
            }
            let Some(binding) =
                self.ubo_bindings.get(binding_point as usize).and_then(|b| *b)
            else {
                continue;
            };
            let array_len = uniform.array_len.max(1) as usize;
            let stride = uniform_block_stride(uniform);
            let count = stride.saturating_mul(array_len);
            let is_bool = is_bool_type(uniform.ty);
            // `bindBufferBase` tracks the live length so a later `bufferData` growth is seen.
            let bound_end = match binding.size {
                Some(size) => binding.offset.saturating_add(size),
                None => self.buffers.get(&binding.id).map_or(0, |b| b.data.len()),
            };
            if let Some(offset) = uniform.vs_offset {
                let base = self.vs_block_bases.get(block_index).copied().unwrap_or(0);
                let local = offset.saturating_sub(base) as usize;
                let byte = binding.offset.saturating_add(local.saturating_mul(4));
                if byte.saturating_add(count.saturating_mul(4)) <= bound_end {
                    self.ubo_copies.push(UniformBlockCopy {
                        is_vs: true,
                        dst: offset as usize,
                        buffer_id: binding.id,
                        byte,
                        count,
                        is_bool,
                    });
                }
            }
            if let Some(offset) = uniform.fs_offset {
                let base = self.fs_block_bases.get(block_index).copied().unwrap_or(0);
                let local = offset.saturating_sub(base) as usize;
                let byte = binding.offset.saturating_add(local.saturating_mul(4));
                if byte.saturating_add(count.saturating_mul(4)) <= bound_end {
                    self.ubo_copies.push(UniformBlockCopy {
                        is_vs: false,
                        dst: offset as usize,
                        buffer_id: binding.id,
                        byte,
                        count,
                        is_bool,
                    });
                }
            }
        }
        let mut changed = false;
        for index in 0..self.ubo_copies.len() {
            let Some(copy) = self.ubo_copies.get(index).copied() else { continue };
            let Some(buffer) = self.buffers.get(&copy.buffer_id) else { continue };
            let Some(program) = self.programs.get_mut(&pid) else { return };
            let uniforms = if copy.is_vs {
                &mut program.vs_uniforms
            } else {
                &mut program.fs_uniforms
            };
            for i in 0..copy.count {
                let base = copy.byte + i * 4;
                let mut value = read_f32(buffer.data.get(base..base + 4));
                if copy.is_bool {
                    value = bool_lane(value);
                }
                if let Some(slot) = uniforms.get_mut(copy.dst + i) {
                    if *slot != value {
                        *slot = value;
                        changed = true;
                    }
                }
            }
        }
        if let Some(program) = self.programs.get_mut(&pid) {
            if changed {
                program.uniform_gen = program.uniform_gen.wrapping_add(1);
            }
            program.ubo_sync_generation = generation;
        }
    }

}

fn type_size(ty: u32) -> Option<usize> {
    match ty {
        constants::BYTE | constants::UNSIGNED_BYTE => Some(1),
        constants::SHORT | constants::UNSIGNED_SHORT | constants::HALF_FLOAT => Some(2),
        constants::INT
        | constants::UNSIGNED_INT
        | constants::FLOAT
        | constants::INT_2_10_10_10_REV
        | constants::UNSIGNED_INT_2_10_10_10_REV => Some(4),
        _ => None,
    }
}

/// Matrix attribute column count (`1` for non-matrix types).
fn attribute_columns(ty: GlType) -> usize {
    match ty {
        GlType::Mat2 | GlType::Mat2x3 | GlType::Mat2x4 => 2,
        GlType::Mat3 | GlType::Mat3x2 | GlType::Mat3x4 => 3,
        GlType::Mat4 | GlType::Mat4x2 | GlType::Mat4x3 => 4,
        _ => 1,
    }
}

/// f32 slots one uniform value (or one block-array element) occupies in its buffer.
fn uniform_block_stride(uniform: &link::LinkedUniform) -> usize {
    let scalar = uniform.ty.scalar_count();
    if !uniform.is_std140 {
        return scalar;
    }
    let cols = attribute_columns(uniform.ty);
    // std140 pads every matrix column to four floats.
    let element = if cols > 1 { cols * 4 } else { scalar };
    if uniform.array_stride > 0 {
        uniform.array_stride as usize
    } else if uniform.array_len > 1 {
        element.div_ceil(4) * 4
    } else {
        element
    }
}

fn read_u16(data: &[u8], base: usize) -> Option<u16> {
    let bytes = data.get(base..base.saturating_add(2))?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_i16(data: &[u8], base: usize) -> Option<i16> {
    read_u16(data, base).map(|v| v as i16)
}

fn read_u32(data: &[u8], base: usize) -> Option<u32> {
    let bytes = data.get(base..base.saturating_add(4))?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_i32(data: &[u8], base: usize) -> Option<i32> {
    read_u32(data, base).map(|v| v as i32)
}

fn read_f32(bytes: Option<&[u8]>) -> f32 {
    match bytes {
        Some(bytes) if bytes.len() == 4 => {
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }
        _ => 0.0,
    }
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = (bits >> 10) & 0x1F;
    let mantissa = bits & 0x03FF;
    let magnitude = match exponent {
        0 => (mantissa as f32) * 2f32.powi(-24),
        31 => {
            if mantissa == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + mantissa as f32 / 1024.0) * 2f32.powi(exponent as i32 - 15),
    };
    sign * magnitude
}

/// Encodes `src` floats as little-endian binary16 bytes in `out` (2 bytes per float).
fn f32_to_f16_slice(src: &[f32], out: &mut [u8]) {
    let count = src.len().min(out.len() / 2);
    let mut index = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        const F16_FAST_MIN: f32 = f32::from_bits(0x3880_0000);
        const F16_FAST_MAX: f32 = f32::from_bits(0x477f_f000);
        const F16_FAST_ROUND_BIAS: i32 = 0x0fff - 0x3800_0000;
        while index + 4 <= count {
            let bits = f32x4(src[index], src[index + 1], src[index + 2], src[index + 3]);
            let abs = v128_and(bits, i32x4_splat(0x7fff_ffff));
            let normal = v128_and(
                f32x4_ge(abs, f32x4_splat(F16_FAST_MIN)),
                f32x4_lt(abs, f32x4_splat(F16_FAST_MAX)),
            );
            let valid = v128_or(normal, i32x4_eq(abs, i32x4_splat(0)));
            if i8x16_bitmask(valid) == 0xffff {
                let sign = i32x4_shl(u32x4_shr(bits, 31), 15);
                let round_bit = u32x4_shr(i32x4_shl(abs, 18), 31);
                let rounded = i32x4_add(
                    i32x4_add(abs, i32x4_splat(F16_FAST_ROUND_BIAS)),
                    round_bit,
                );
                let half = v128_or(sign, v128_and(u32x4_shr(rounded, 13), normal));
                let packed = u16x8_narrow_i32x4(half, half);
                let lo = i64x2_extract_lane::<0>(packed) as u64;
                out[index * 2..index * 2 + 8].copy_from_slice(&lo.to_le_bytes());
            } else {
                for lane in 0..4 {
                    let half = crate::texture::f32_to_f16(src[index + lane]);
                    let at = (index + lane) * 2;
                    out[at..at + 2].copy_from_slice(&half.to_le_bytes());
                }
            }
            index += 4;
        }
    }
    while index < count {
        let half = crate::texture::f32_to_f16(src[index]);
        let at = index * 2;
        out[at..at + 2].copy_from_slice(&half.to_le_bytes());
        index += 1;
    }
}

/// Decodes binary16 bit patterns in `src` to f32 values in `out`.
#[allow(dead_code)]
fn f16_to_f32_slice(src: &[u16], out: &mut [f32]) {
    let count = src.len().min(out.len());
    let mut index = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        while index + 4 <= count {
            let raw = u64::from(src[index])
                | (u64::from(src[index + 1]) << 16)
                | (u64::from(src[index + 2]) << 32)
                | (u64::from(src[index + 3]) << 48);
            let lanes = u32x4_extend_low_u16x8(i64x2(raw as i64, 0));
            let abs = v128_and(lanes, i32x4_splat(0x7fff));
            let exp = u32x4_shr(abs, 10);
            let zero = i32x4_splat(0);
            let is_zero = i32x4_eq(abs, zero);
            let valid = v128_or(
                v128_and(i32x4_ne(exp, zero), i32x4_lt(exp, i32x4_splat(31))),
                is_zero,
            );
            if i8x16_bitmask(valid) == 0xffff {
                let sign = i32x4_shl(v128_and(lanes, i32x4_splat(0x8000)), 16);
                let normal = v128_or(
                    sign,
                    i32x4_add(i32x4_shl(abs, 13), i32x4_splat(0x3800_0000)),
                );
                let result = v128_bitselect(sign, normal, is_zero);
                let lo = i64x2_extract_lane::<0>(result) as u64;
                let hi = i64x2_extract_lane::<1>(result) as u64;
                out[index] = f32::from_bits(lo as u32);
                out[index + 1] = f32::from_bits((lo >> 32) as u32);
                out[index + 2] = f32::from_bits(hi as u32);
                out[index + 3] = f32::from_bits((hi >> 32) as u32);
            } else {
                for lane in 0..4 {
                    out[index + lane] = crate::texture::f16_to_f32(src[index + lane]);
                }
            }
            index += 4;
        }
    }
    while index < count {
        out[index] = crate::texture::f16_to_f32(src[index]);
        index += 1;
    }
}

fn read_attrib_component(data: &[u8], base: usize, ty: u32, normalized: bool) -> f32 {
    match ty {
        constants::BYTE => data.get(base).map_or(0.0, |&byte| {
            let value = byte as i8;
            if normalized {
                (value as f32 / 127.0).max(-1.0)
            } else {
                value as f32
            }
        }),
        constants::UNSIGNED_BYTE => data.get(base).map_or(0.0, |&byte| {
            if normalized {
                byte as f32 / 255.0
            } else {
                byte as f32
            }
        }),
        constants::SHORT => read_i16(data, base).map_or(0.0, |value| {
            if normalized {
                (value as f32 / 32767.0).max(-1.0)
            } else {
                value as f32
            }
        }),
        constants::UNSIGNED_SHORT => read_u16(data, base).map_or(0.0, |value| {
            if normalized {
                value as f32 / 65535.0
            } else {
                value as f32
            }
        }),
        constants::INT => read_i32(data, base).map_or(0.0, |value| value as f32),
        constants::UNSIGNED_INT => read_u32(data, base).map_or(0.0, |value| value as f32),
        constants::HALF_FLOAT => read_u16(data, base).map_or(0.0, f16_to_f32),
        constants::FLOAT => read_f32(data.get(base..base.saturating_add(4))),
        _ => 0.0,
    }
}

/// Reads one lane of a packed `2_10_10_10_REV` vertex attribute.
fn read_packed_attrib_component(
    data: &[u8],
    base: usize,
    ty: u32,
    comp: usize,
    normalized: bool,
) -> f32 {
    let Some(word) = read_u32(data, base) else { return 0.0 };
    if ty == constants::INT_2_10_10_10_REV {
        let (bits, shift) = if comp == 3 { (2u32, 30u32) } else { (10, 10 * comp as u32) };
        let mask = (1u32 << bits) - 1;
        let raw = (word >> shift) & mask;
        let sign_bit = 1u32 << (bits - 1);
        let value = if raw & sign_bit != 0 { raw as i32 - (1i32 << bits) } else { raw as i32 };
        if normalized {
            let denom = if bits == 2 { 1.0 } else { 511.0 };
            (value as f32 / denom).clamp(-1.0, 1.0)
        } else {
            value as f32
        }
    } else {
        let (bits, shift) = if comp == 3 { (2u32, 30u32) } else { (10, 10 * comp as u32) };
        let raw = (word >> shift) & ((1u32 << bits) - 1);
        if normalized {
            let denom = if bits == 2 { 3.0 } else { 1023.0 };
            raw as f32 / denom
        } else {
            raw as f32
        }
    }
}

/// Reads one tightly packed `f32`; out-of-bounds reads are `0.0` like `read_attrib_component`.
fn read_float1(data: &[u8], base: usize) -> f32 {
    read_f32(data.get(base..base.saturating_add(4)))
}

fn read_float2(data: &[u8], base: usize) -> [f32; 2] {
    if let Some(bytes) = data.get(base..base.saturating_add(8)) {
        return [
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        ];
    }
    [
        read_f32(data.get(base..base.saturating_add(4))),
        read_f32(data.get(base.saturating_add(4)..base.saturating_add(8))),
    ]
}

fn read_float3(data: &[u8], base: usize) -> [f32; 3] {
    if let Some(bytes) = data.get(base..base.saturating_add(12)) {
        return [
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        ];
    }
    [
        read_f32(data.get(base..base.saturating_add(4))),
        read_f32(data.get(base.saturating_add(4)..base.saturating_add(8))),
        read_f32(data.get(base.saturating_add(8)..base.saturating_add(12))),
    ]
}

fn read_float4(data: &[u8], base: usize) -> [f32; 4] {
    if let Some(bytes) = data.get(base..base.saturating_add(16)) {
        return [
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        ];
    }
    [
        read_f32(data.get(base..base.saturating_add(4))),
        read_f32(data.get(base.saturating_add(4)..base.saturating_add(8))),
        read_f32(data.get(base.saturating_add(8)..base.saturating_add(12))),
        read_f32(data.get(base.saturating_add(12)..base.saturating_add(16))),
    ]
}

/// Mutable view of one attribute slot's four 16-lane input vectors.
#[inline]
fn input_quad_mut(
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    slot: usize,
) -> Option<&mut [Lane16; 4]> {
    inputs.get_mut(slot..slot.saturating_add(4))?.try_into().ok()
}

/// Reads one float element as four components, filling WebGL defaults for missing components.
#[inline(never)]
fn read_float_element(attrib: &ResolvedAttrib, data: &[u8], base: usize) -> (f32, f32, f32, f32) {
    match attrib.size {
        1 => (read_float1(data, base), 0.0, 0.0, 1.0),
        2 => {
            let value = read_float2(data, base);
            (value[0], value[1], 0.0, 1.0)
        }
        3 => {
            let value = read_float3(data, base);
            (value[0], value[1], value[2], 1.0)
        }
        _ => {
            let value = read_float4(data, base);
            (value[0], value[1], value[2], value[3])
        }
    }
}

/// Reads one 4-byte-aligned float element, or `None` when unaligned or out of bounds.
#[inline(always)]
fn read_float_element_aligned(
    attrib: &ResolvedAttrib,
    floats: &[[u8; 4]],
    base: usize,
) -> Option<(f32, f32, f32, f32)> {
    if base & 3 != 0 {
        return None;
    }
    let size = attrib.size.clamp(1, 4);
    let start = base >> 2;
    let Some(chunk) = floats.get(start..start + size) else { return None };
    match size {
        1 => {
            let Some(&[a]) = chunk.first_chunk::<1>() else { return None };
            Some((f32::from_le_bytes(a), 0.0, 0.0, 1.0))
        }
        2 => {
            let Some(&[a, b]) = chunk.first_chunk::<2>() else { return None };
            Some((f32::from_le_bytes(a), f32::from_le_bytes(b), 0.0, 1.0))
        }
        3 => {
            let Some(&[a, b, c]) = chunk.first_chunk::<3>() else { return None };
            Some((f32::from_le_bytes(a), f32::from_le_bytes(b), f32::from_le_bytes(c), 1.0))
        }
        _ => {
            let Some(&[a, b, c, d]) = chunk.first_chunk::<4>() else { return None };
            Some((
                f32::from_le_bytes(a),
                f32::from_le_bytes(b),
                f32::from_le_bytes(c),
                f32::from_le_bytes(d),
            ))
        }
    }
}

/// Reads one float element from an aligned slice, falling back to the byte-wise path.
#[inline(always)]
fn read_float_element_fast(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
) -> (f32, f32, f32, f32) {
    if attrib.offset & 3 == 0 && attrib.stride & 3 == 0 {
        let (floats, _) = data.as_chunks::<4>();
        if let Some(value) = read_float_element_aligned(attrib, floats, base) {
            return value;
        }
    }
    read_float_element(attrib, data, base)
}

/// Byte-wise fallback of `write_float_element` for unaligned or short elements.
#[inline(never)]
fn write_float_element_slow(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let (a, b, c, d) = read_float_element(attrib, data, base);
    if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
        quad[0] = Lane16::splat_f32(a);
        quad[1] = Lane16::splat_f32(b);
        quad[2] = Lane16::splat_f32(c);
        quad[3] = Lane16::splat_f32(d);
    }
}

/// Splats one float element, used when every lane shares the same instance element.
fn write_float_element(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if attrib.offset & 3 == 0 && attrib.stride & 3 == 0 {
        let (floats, _) = data.as_chunks::<4>();
        if let Some((a, b, c, d)) = read_float_element_aligned(attrib, floats, base) {
            if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
                quad[0] = Lane16::splat_f32(a);
                quad[1] = Lane16::splat_f32(b);
                quad[2] = Lane16::splat_f32(c);
                quad[3] = Lane16::splat_f32(d);
            }
            return;
        }
    }
    write_float_element_slow(attrib, data, base, inputs);
}

/// Reads one 1-component element, zero-filling when the slice is short.
#[inline(always)]
fn read_elem1(words: &[[u8; 4]], at: usize) -> (f32,) {
    let Some(chunk) = words.get(at..at + 1) else { return (0.0,) };
    let Some(&[a]) = chunk.first_chunk::<1>() else { return (0.0,) };
    (f32::from_le_bytes(a),)
}

/// Reads one 2-component element, zero-filling when the slice is short.
#[inline(always)]
fn read_elem2(words: &[[u8; 4]], at: usize) -> (f32, f32) {
    let Some(chunk) = words.get(at..at + 2) else { return (0.0, 0.0) };
    let Some(&[a, b]) = chunk.first_chunk::<2>() else { return (0.0, 0.0) };
    (f32::from_le_bytes(a), f32::from_le_bytes(b))
}

/// Reads one 3-component element, zero-filling when the slice is short.
#[inline(always)]
fn read_elem3(words: &[[u8; 4]], at: usize) -> (f32, f32, f32) {
    let Some(chunk) = words.get(at..at + 3) else { return (0.0, 0.0, 0.0) };
    let Some(&[a, b, c]) = chunk.first_chunk::<3>() else { return (0.0, 0.0, 0.0) };
    (f32::from_le_bytes(a), f32::from_le_bytes(b), f32::from_le_bytes(c))
}

/// Reads one 4-component element, zero-filling when the slice is short.
#[inline(always)]
fn read_elem4(words: &[[u8; 4]], at: usize) -> (f32, f32, f32, f32) {
    let Some(chunk) = words.get(at..at + 4) else { return (0.0, 0.0, 0.0, 0.0) };
    let Some(&[a, b, c, d]) = chunk.first_chunk::<4>() else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    (
        f32::from_le_bytes(a),
        f32::from_le_bytes(b),
        f32::from_le_bytes(c),
        f32::from_le_bytes(d),
    )
}

/// Fills the four 4-lane quads of a 1-component attribute from the per-lane word bases.
#[inline(never)]
fn fill_lane_quads_1(words: &[[u8; 4]], bases: &[usize; 16], quad: &mut [Lane16; 4]) {
    let mut q = 0;
    while q < 4 {
        let lane = q * 4;
        let mut values = [0.0f32; 4];
        for (offset, value) in values.iter_mut().enumerate() {
            let Some(&at) = bases.get(lane + offset) else { return };
            let Some(&word) = words.get(at) else { return };
            *value = f32::from_le_bytes(word);
        }
        quad[0].0[q] = Lane4::from_f32s(values[0], values[1], values[2], values[3]);
        q += 1;
    }
}

/// Fills the four 4-lane quads of a 2-component attribute from the per-lane word bases.
#[inline(never)]
fn fill_lane_quads_2(words: &[[u8; 4]], bases: &[usize; 16], quad: &mut [Lane16; 4]) {
    let mut q = 0;
    while q < 4 {
        let lane = q * 4;
        let mut rows = [Lane4::zero(); 4];
        for (offset, row) in rows.iter_mut().enumerate() {
            let Some(&at) = bases.get(lane + offset) else { return };
            let Some(chunk) = words.get(at..at + 2) else { return };
            let Some(&[a, b]) = chunk.first_chunk::<2>() else { return };
            *row = Lane4::from_f32s(
                f32::from_le_bytes(a),
                f32::from_le_bytes(b),
                f32::from_le_bytes(a),
                f32::from_le_bytes(b),
            );
        }
        let rows = Lane4::transpose4(rows);
        quad[0].0[q] = rows[0];
        quad[1].0[q] = rows[1];
        q += 1;
    }
}

/// Fills the four 4-lane quads of a 3-component attribute from the per-lane word bases.
#[inline(never)]
fn fill_lane_quads_3(words: &[[u8; 4]], bases: &[usize; 16], quad: &mut [Lane16; 4]) {
    let mut q = 0;
    while q < 4 {
        let lane = q * 4;
        let mut rows = [Lane4::zero(); 4];
        for (offset, row) in rows.iter_mut().enumerate() {
            let Some(&at) = bases.get(lane + offset) else { return };
            let Some(chunk) = words.get(at..at + 3) else { return };
            let Some(&[a, b, c]) = chunk.first_chunk::<3>() else { return };
            let a = f32::from_le_bytes(a);
            *row = Lane4::from_f32s(a, f32::from_le_bytes(b), f32::from_le_bytes(c), a);
        }
        let rows = Lane4::transpose4(rows);
        quad[0].0[q] = rows[0];
        quad[1].0[q] = rows[1];
        quad[2].0[q] = rows[2];
        q += 1;
    }
}

/// Fills the four 4-lane quads of a 4-component attribute from the per-lane word bases.
#[inline(never)]
fn fill_lane_quads_4(words: &[[u8; 4]], bases: &[usize; 16], quad: &mut [Lane16; 4]) {
    let mut q = 0;
    while q < 4 {
        let lane = q * 4;
        let mut rows = [Lane4::zero(); 4];
        for (offset, row) in rows.iter_mut().enumerate() {
            let Some(&at) = bases.get(lane + offset) else { return };
            let Some(chunk) = words.get(at..at + 4) else { return };
            let Some(&[a, b, c, d]) = chunk.first_chunk::<4>() else { return };
            *row = Lane4::from_f32s(
                f32::from_le_bytes(a),
                f32::from_le_bytes(b),
                f32::from_le_bytes(c),
                f32::from_le_bytes(d),
            );
        }
        let rows = Lane4::transpose4(rows);
        quad[0].0[q] = rows[0];
        quad[1].0[q] = rows[1];
        quad[2].0[q] = rows[2];
        quad[3].0[q] = rows[3];
        q += 1;
    }
}

/// Reads 16 consecutive elements of a fixed stride from a validated span, with constant
/// offsets so every access is bounds-check-free.
#[inline(never)]
fn fill_sequential_const<const STEP: usize, const SIZE: usize, const LEN: usize>(
    floats: &[[u8; 4]],
    start: usize,
    quad: &mut [Lane16; 4],
) -> bool {
    let Some(span) = floats.get(start..start + LEN) else { return false };
    let (chunks, _) = span.as_chunks::<LEN>();
    let Some(window) = chunks.first() else { return false };
    macro_rules! lane_val {
        ($q:literal, $j:literal, $comp:literal) => {
            f32::from_le_bytes(window[($q * 4 + $j) * STEP + $comp])
        };
    }
    macro_rules! set_col {
        ($q:literal, $col:literal, $comp:literal) => {
            quad[$col].0[$q] = Lane4::from_f32s(
                lane_val!($q, 0, $comp),
                lane_val!($q, 1, $comp),
                lane_val!($q, 2, $comp),
                lane_val!($q, 3, $comp),
            );
        };
    }
    macro_rules! all_quads {
        ($col:literal, $comp:literal) => {
            set_col!(0, $col, $comp);
            set_col!(1, $col, $comp);
            set_col!(2, $col, $comp);
            set_col!(3, $col, $comp);
        };
    }
    match SIZE {
        1 => {
            quad[1] = Lane16::splat_f32(0.0);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
            all_quads!(0, 0);
        }
        2 => {
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
            all_quads!(0, 0);
            all_quads!(1, 1);
        }
        3 => {
            quad[3] = Lane16::splat_f32(1.0);
            all_quads!(0, 0);
            all_quads!(1, 1);
            all_quads!(2, 2);
        }
        _ => {
            all_quads!(0, 0);
            all_quads!(1, 1);
            all_quads!(2, 2);
            all_quads!(3, 3);
        }
    }
    true
}

/// Reads two 8-lane runs of fixed stride from validated spans, filling quads 0-1 from `start0`
/// and quads 2-3 from `start1`, with constant offsets so every access is bounds-check-free.
#[inline(never)]
fn fill_sequential_halves_const<const STEP: usize, const SIZE: usize, const LEN: usize>(
    floats: &[[u8; 4]],
    start0: usize,
    start1: usize,
    quad: &mut [Lane16; 4],
) -> bool {
    let Some(span0) = floats.get(start0..start0 + LEN) else { return false };
    let Some(span1) = floats.get(start1..start1 + LEN) else { return false };
    let (chunks0, _) = span0.as_chunks::<LEN>();
    let (chunks1, _) = span1.as_chunks::<LEN>();
    let Some(w0) = chunks0.first() else { return false };
    let Some(w1) = chunks1.first() else { return false };
    macro_rules! lane_val {
        ($w:ident, $q:literal, $j:literal, $comp:literal) => {
            f32::from_le_bytes($w[($q * 4 + $j) * STEP + $comp])
        };
    }
    macro_rules! set_col {
        ($col:literal, $comp:literal) => {
            quad[$col].0[0] = Lane4::from_f32s(
                lane_val!(w0, 0, 0, $comp),
                lane_val!(w0, 0, 1, $comp),
                lane_val!(w0, 0, 2, $comp),
                lane_val!(w0, 0, 3, $comp),
            );
            quad[$col].0[1] = Lane4::from_f32s(
                lane_val!(w0, 1, 0, $comp),
                lane_val!(w0, 1, 1, $comp),
                lane_val!(w0, 1, 2, $comp),
                lane_val!(w0, 1, 3, $comp),
            );
            quad[$col].0[2] = Lane4::from_f32s(
                lane_val!(w1, 0, 0, $comp),
                lane_val!(w1, 0, 1, $comp),
                lane_val!(w1, 0, 2, $comp),
                lane_val!(w1, 0, 3, $comp),
            );
            quad[$col].0[3] = Lane4::from_f32s(
                lane_val!(w1, 1, 0, $comp),
                lane_val!(w1, 1, 1, $comp),
                lane_val!(w1, 1, 2, $comp),
                lane_val!(w1, 1, 3, $comp),
            );
        };
    }
    match SIZE {
        1 => {
            quad[1] = Lane16::splat_f32(0.0);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
            set_col!(0, 0);
        }
        2 => {
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
            set_col!(0, 0);
            set_col!(1, 1);
        }
        3 => {
            quad[3] = Lane16::splat_f32(1.0);
            set_col!(0, 0);
            set_col!(1, 1);
            set_col!(2, 2);
        }
        _ => {
            set_col!(0, 0);
            set_col!(1, 1);
            set_col!(2, 2);
            set_col!(3, 3);
        }
    }
    true
}

/// Splats one aligned element into all 16 lanes of `quad`.
#[inline(always)]
fn write_uniform_lane(words: &[[u8; 4]], at: usize, size: usize, quad: &mut [Lane16; 4]) {
    match size {
        1 => {
            let (a,) = read_elem1(words, at);
            quad[0] = Lane16::splat_f32(a);
            quad[1] = Lane16::splat_f32(0.0);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
        }
        2 => {
            let (a, b) = read_elem2(words, at);
            quad[0] = Lane16::splat_f32(a);
            quad[1] = Lane16::splat_f32(b);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
        }
        3 => {
            let (a, b, c) = read_elem3(words, at);
            quad[0] = Lane16::splat_f32(a);
            quad[1] = Lane16::splat_f32(b);
            quad[2] = Lane16::splat_f32(c);
            quad[3] = Lane16::splat_f32(1.0);
        }
        _ => {
            let (a, b, c, d) = read_elem4(words, at);
            quad[0] = Lane16::splat_f32(a);
            quad[1] = Lane16::splat_f32(b);
            quad[2] = Lane16::splat_f32(c);
            quad[3] = Lane16::splat_f32(d);
        }
    }
}

/// Reads 1-4 contiguous `f32` components per lane from a 4-byte-aligned buffer. Returns
/// false for unaligned layouts or lanes that read past `data`, so the caller falls back to
/// the byte-wise path that zero-fills the components a short element lacks.
fn write_float_lanes_contiguous(
    attrib: &ResolvedAttrib,
    data: &[u8],
    bases: &[usize; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) -> bool {
    if attrib.offset & 3 != 0 || attrib.stride & 3 != 0 {
        return false;
    }
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else { return false };
    let size = match attrib.size {
        0 | 1 => 1,
        2 => 2,
        3 => 3,
        _ => 4,
    };
    let (floats, _) = data.as_chunks::<4>();
    let first = bases[0];
    if first & 3 != 0 {
        return false;
    }
    let mut end = (first >> 2) + size;
    for &base in &bases[1..] {
        if base & 3 != 0 {
            return false;
        }
        let at_end = (base >> 2) + size;
        if at_end > end {
            end = at_end;
        }
    }
    if end > floats.len() {
        return false;
    }
    // One shared instance element splats all 16 lanes from a single read.
    let mut uniform = bases[1] == first;
    if uniform {
        for &base in &bases[2..] {
            uniform &= base == first;
        }
    }
    if uniform {
        write_uniform_lane(floats, first >> 2, size, quad);
        return true;
    }
    let step = attrib.stride >> 2;
    let sequential_end = attrib
        .stride
        .checked_mul(15)
        .and_then(|delta| first.checked_add(delta));
    if step >= size && sequential_end == Some(bases[15]) {
        let mut is_sequential = true;
        for lane in 1..15 {
            is_sequential &= bases[lane] == first + lane * attrib.stride;
        }
        if is_sequential {
            let start = first >> 2;
            macro_rules! try_const {
                ($step:literal, $size:literal) => {
                    if step == $step && size == $size {
                        return fill_sequential_const::<$step, $size, { 15 * $step + $size }>(
                            floats, start, quad,
                        );
                    }
                };
            }
            try_const!(1, 1);
            try_const!(2, 2);
            try_const!(3, 3);
            try_const!(4, 4);
            try_const!(6, 3);
            try_const!(7, 3);
            try_const!(8, 3);
            try_const!(8, 2);
            try_const!(7, 1);
            try_const!(3, 2);
            try_const!(4, 3);
            try_const!(5, 3);
            let span_len = 15 * step + size;
            if floats.get(start..start + span_len).is_none() {
                return false;
            }
            let word_bases = core::array::from_fn(|lane| start + lane * step);
            match size {
                1 => {
                    fill_lane_quads_1(floats, &word_bases, quad);
                    quad[1] = Lane16::splat_f32(0.0);
                    quad[2] = Lane16::splat_f32(0.0);
                    quad[3] = Lane16::splat_f32(1.0);
                }
                2 => {
                    fill_lane_quads_2(floats, &word_bases, quad);
                    quad[2] = Lane16::splat_f32(0.0);
                    quad[3] = Lane16::splat_f32(1.0);
                }
                3 => {
                    fill_lane_quads_3(floats, &word_bases, quad);
                    quad[3] = Lane16::splat_f32(1.0);
                }
                _ => fill_lane_quads_4(floats, &word_bases, quad),
            }
            return true;
        }
    }
    let word_bases = core::array::from_fn(|lane| bases[lane] >> 2);
    match size {
        1 => {
            fill_lane_quads_1(floats, &word_bases, quad);
            quad[1] = Lane16::splat_f32(0.0);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
        }
        2 => {
            fill_lane_quads_2(floats, &word_bases, quad);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
        }
        3 => {
            fill_lane_quads_3(floats, &word_bases, quad);
            quad[3] = Lane16::splat_f32(1.0);
        }
        _ => fill_lane_quads_4(floats, &word_bases, quad),
    }
    true
}

/// Fast path for 16 consecutive vertex indices, validating only the endpoints.
#[inline(never)]
fn write_float_lanes_sequential(
    attrib: &ResolvedAttrib,
    data: &[u8],
    first_index: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) -> bool {
    if attrib.offset & 3 != 0 || attrib.stride & 3 != 0 {
        return false;
    }
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else { return false };
    let size = match attrib.size {
        0 | 1 => 1,
        2 => 2,
        3 => 3,
        _ => 4,
    };
    let Some(last_index) = first_index.checked_add(15) else { return false };
    let stride = attrib.stride;
    let Some(first_base) = (first_index as usize)
        .checked_mul(stride)
        .and_then(|value| value.checked_add(attrib.offset))
    else {
        return false;
    };
    let Some(last_base) = (last_index as usize)
        .checked_mul(stride)
        .and_then(|value| value.checked_add(attrib.offset))
    else {
        return false;
    };
    if first_base & 3 != 0 {
        return false;
    }
    let (floats, _) = data.as_chunks::<4>();
    let end = (last_base >> 2) + size;
    if end > floats.len() {
        return false;
    }
    let start = first_base >> 2;
    let step = stride >> 2;
    if step == 0 {
        write_uniform_lane(floats, start, size, quad);
        return true;
    }
    if step < size {
        return false;
    }
    macro_rules! try_const {
        ($step:literal, $size:literal) => {
            if step == $step && size == $size {
                return fill_sequential_const::<$step, $size, { 15 * $step + $size }>(
                    floats, start, quad,
                );
            }
        };
    }
    try_const!(1, 1);
    try_const!(2, 2);
    try_const!(3, 3);
    try_const!(4, 4);
    try_const!(6, 3);
    try_const!(7, 3);
    try_const!(8, 3);
    try_const!(8, 2);
    try_const!(7, 1);
    try_const!(3, 2);
    try_const!(4, 3);
    try_const!(5, 3);
    let span_len = 15 * step + size;
    if floats.get(start..start + span_len).is_none() {
        return false;
    }
    let bases = core::array::from_fn(|lane| start + lane * step);
    match size {
        1 => {
            fill_lane_quads_1(floats, &bases, quad);
            quad[1] = Lane16::splat_f32(0.0);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
        }
        2 => {
            fill_lane_quads_2(floats, &bases, quad);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
        }
        3 => {
            fill_lane_quads_3(floats, &bases, quad);
            quad[3] = Lane16::splat_f32(1.0);
        }
        _ => fill_lane_quads_4(floats, &bases, quad),
    }
    true
}

/// Fast path for two contiguous 8-lane runs, validating only the run endpoints.
#[inline(never)]
fn write_float_lanes_halves(
    attrib: &ResolvedAttrib,
    data: &[u8],
    first_index: u32,
    second_index: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) -> bool {
    if attrib.offset & 3 != 0 || attrib.stride & 3 != 0 {
        return false;
    }
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else { return false };
    let size = match attrib.size {
        0 | 1 => 1,
        2 => 2,
        3 => 3,
        _ => 4,
    };
    if first_index.checked_add(7).is_none() || second_index.checked_add(7).is_none() {
        return false;
    }
    let stride = attrib.stride;
    let Some(first_base) = (first_index as usize)
        .checked_mul(stride)
        .and_then(|value| value.checked_add(attrib.offset))
    else {
        return false;
    };
    let Some(second_base) = (second_index as usize)
        .checked_mul(stride)
        .and_then(|value| value.checked_add(attrib.offset))
    else {
        return false;
    };
    if first_base & 3 != 0 || second_base & 3 != 0 {
        return false;
    }
    let step = stride >> 2;
    if step < size {
        return false;
    }
    let (floats, _) = data.as_chunks::<4>();
    let start0 = first_base >> 2;
    let start1 = second_base >> 2;
    let Some(span) = step.checked_mul(7).and_then(|value| value.checked_add(size)) else {
        return false;
    };
    let Some(end0) = start0.checked_add(span) else { return false };
    let Some(end1) = start1.checked_add(span) else { return false };
    if end0 > floats.len() || end1 > floats.len() {
        return false;
    }
    macro_rules! try_const {
        ($step:literal, $size:literal) => {
            if step == $step && size == $size {
                return fill_sequential_halves_const::<$step, $size, { 7 * $step + $size }>(
                    floats, start0, start1, quad,
                );
            }
        };
    }
    try_const!(1, 1);
    try_const!(2, 2);
    try_const!(3, 3);
    try_const!(4, 4);
    try_const!(6, 3);
    try_const!(7, 3);
    try_const!(8, 3);
    try_const!(8, 2);
    try_const!(7, 1);
    try_const!(3, 2);
    try_const!(4, 3);
    try_const!(5, 3);
    false
}

/// Writes per-lane float components, selecting the component count once per attribute.
#[inline(never)]
fn write_float_lanes(
    attrib: &ResolvedAttrib,
    data: &[u8],
    bases: &[usize; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if write_float_lanes_contiguous(attrib, data, bases, inputs) {
        return;
    }
    write_float_lanes_slow(attrib, data, bases, inputs);
}

/// Reads one little-endian component, matching the byte-wise `read_floatN` fallback exactly.
#[inline(always)]
fn read_float_component(data: &[u8], base: usize, comp: usize) -> f32 {
    let at = base.saturating_add(comp.saturating_mul(4));
    read_f32(data.get(at..at.saturating_add(4)))
}

/// Slow byte-wise fallback for unaligned or short float attributes.
#[inline(never)]
fn write_float_lanes_slow(
    attrib: &ResolvedAttrib,
    data: &[u8],
    bases: &[usize; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else { return };
    let read = |base: usize, comp: usize| read_float_component(data, base, comp);
    match attrib.size {
        1 => {
            quad[1] = Lane16::splat_f32(0.0);
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
            let mut q = 0;
            while q < 4 {
                let l = q * 4;
                let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
                    bases.get(l),
                    bases.get(l + 1),
                    bases.get(l + 2),
                    bases.get(l + 3),
                ) else {
                    break;
                };
                quad[0].0[q] = Lane4::from_f32s(
                    read(b0, 0),
                    read(b1, 0),
                    read(b2, 0),
                    read(b3, 0),
                );
                q += 1;
            }
        }
        2 => {
            quad[2] = Lane16::splat_f32(0.0);
            quad[3] = Lane16::splat_f32(1.0);
            let mut q = 0;
            while q < 4 {
                let l = q * 4;
                let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
                    bases.get(l),
                    bases.get(l + 1),
                    bases.get(l + 2),
                    bases.get(l + 3),
                ) else {
                    break;
                };
                quad[0].0[q] =
                    Lane4::from_f32s(read(b0, 0), read(b1, 0), read(b2, 0), read(b3, 0));
                quad[1].0[q] =
                    Lane4::from_f32s(read(b0, 1), read(b1, 1), read(b2, 1), read(b3, 1));
                q += 1;
            }
        }
        3 => {
            quad[3] = Lane16::splat_f32(1.0);
            let mut q = 0;
            while q < 4 {
                let l = q * 4;
                let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
                    bases.get(l),
                    bases.get(l + 1),
                    bases.get(l + 2),
                    bases.get(l + 3),
                ) else {
                    break;
                };
                quad[0].0[q] =
                    Lane4::from_f32s(read(b0, 0), read(b1, 0), read(b2, 0), read(b3, 0));
                quad[1].0[q] =
                    Lane4::from_f32s(read(b0, 1), read(b1, 1), read(b2, 1), read(b3, 1));
                quad[2].0[q] =
                    Lane4::from_f32s(read(b0, 2), read(b1, 2), read(b2, 2), read(b3, 2));
                q += 1;
            }
        }
        _ => {
            let mut q = 0;
            while q < 4 {
                let l = q * 4;
                let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
                    bases.get(l),
                    bases.get(l + 1),
                    bases.get(l + 2),
                    bases.get(l + 3),
                ) else {
                    break;
                };
                quad[0].0[q] =
                    Lane4::from_f32s(read(b0, 0), read(b1, 0), read(b2, 0), read(b3, 0));
                quad[1].0[q] =
                    Lane4::from_f32s(read(b0, 1), read(b1, 1), read(b2, 1), read(b3, 1));
                quad[2].0[q] =
                    Lane4::from_f32s(read(b0, 2), read(b1, 2), read(b2, 2), read(b3, 2));
                quad[3].0[q] =
                    Lane4::from_f32s(read(b0, 3), read(b1, 3), read(b2, 3), read(b3, 3));
                q += 1;
            }
        }
    }
}

/// Resolves the byte offset of the element a `divisor` attribute reads for one instance.
fn instance_base(attrib: &ResolvedAttrib, instance: u32) -> usize {
    let element = match attrib.divisor {
        0 => 0,
        1 => instance,
        divisor => instance / divisor,
    };
    (element as usize).saturating_mul(attrib.stride).saturating_add(attrib.offset)
}

/// Which lanes of a 16-lane batch share one instance, classified once per batch.
#[derive(Clone, Copy)]
enum InstanceLanes {
    /// Every lane uses the same instance.
    Same(u32),
    /// Lanes `0..8` use the first instance and `8..16` the second.
    Halves(u32, u32),
    /// Any other run layout.
    Mixed,
}

/// Classifies `instances` once so every per-instance attribute reuses the split.
fn classify_instance_lanes(instances: &[u32; 16]) -> InstanceLanes {
    let first = instances[0];
    let mut same = true;
    for lane in 1..16 {
        same &= instances[lane] == first;
    }
    if same {
        return InstanceLanes::Same(first);
    }
    let second = instances[8];
    let mut left_same = true;
    for lane in 1..8 {
        left_same &= instances[lane] == first;
    }
    let mut right_same = true;
    for lane in 9..16 {
        right_same &= instances[lane] == second;
    }
    if left_same && right_same {
        InstanceLanes::Halves(first, second)
    } else {
        InstanceLanes::Mixed
    }
}

/// Which lane runs a batch's vertex indices follow, classified once per lane pattern.
#[derive(Clone, Copy)]
struct LaneRuns {
    /// Lane `lane` reads index `first + lane`, so one strided read fills the batch.
    sequential: bool,
    /// Lanes `0..8` and `8..16` each read a consecutive run.
    halves: bool,
}

impl LaneRuns {
    /// A batch that follows neither run shape, which the general fetch path handles.
    const GENERAL: Self = Self { sequential: false, halves: false };

    /// Classifies `indices`; every test is branchless so a mixed batch costs no mispredict.
    fn classify(indices: &[u32; 16]) -> Self {
        let first_index = indices[0];
        let mut sequential = true;
        for lane in 1..16 {
            sequential &= indices[lane] == first_index.wrapping_add(lane as u32);
        }
        if sequential {
            return Self { sequential, halves: false };
        }
        let second_index = indices[8];
        let mut left = true;
        for lane in 1..8 {
            left &= indices[lane] == first_index.wrapping_add(lane as u32);
        }
        let mut right = true;
        for lane in 9..16 {
            right &= indices[lane] == second_index.wrapping_add((lane - 8) as u32);
        }
        Self { sequential, halves: left && right }
    }
}

/// Byte-wise fallback of `fetch_float_instance_halves`.
#[inline(never)]
fn fetch_float_instance_halves_slow(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base_a: usize,
    base_b: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let a = read_float_element(attrib, data, base_a);
    let b = read_float_element(attrib, data, base_b);
    if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
        quad[0] = Lane16([
            Lane4::splat_f32(a.0),
            Lane4::splat_f32(a.0),
            Lane4::splat_f32(b.0),
            Lane4::splat_f32(b.0),
        ]);
        quad[1] = Lane16([
            Lane4::splat_f32(a.1),
            Lane4::splat_f32(a.1),
            Lane4::splat_f32(b.1),
            Lane4::splat_f32(b.1),
        ]);
        quad[2] = Lane16([
            Lane4::splat_f32(a.2),
            Lane4::splat_f32(a.2),
            Lane4::splat_f32(b.2),
            Lane4::splat_f32(b.2),
        ]);
        quad[3] = Lane16([
            Lane4::splat_f32(a.3),
            Lane4::splat_f32(a.3),
            Lane4::splat_f32(b.3),
            Lane4::splat_f32(b.3),
        ]);
    }
}

/// Fills a per-instance float attribute split into two 8-lane instance halves.
#[inline(never)]
fn fetch_float_instance_halves(
    attrib: &ResolvedAttrib,
    data: &[u8],
    first: u32,
    second: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let base_a = instance_base(attrib, first);
    let base_b = instance_base(attrib, second);
    if attrib.offset & 3 == 0 && attrib.stride & 3 == 0 {
        let (floats, _) = data.as_chunks::<4>();
        let a = read_float_element_aligned(attrib, floats, base_a);
        let b = read_float_element_aligned(attrib, floats, base_b);
        if let (Some(a), Some(b)) = (a, b) {
            if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
                quad[0] = Lane16([
                    Lane4::splat_f32(a.0),
                    Lane4::splat_f32(a.0),
                    Lane4::splat_f32(b.0),
                    Lane4::splat_f32(b.0),
                ]);
                quad[1] = Lane16([
                    Lane4::splat_f32(a.1),
                    Lane4::splat_f32(a.1),
                    Lane4::splat_f32(b.1),
                    Lane4::splat_f32(b.1),
                ]);
                quad[2] = Lane16([
                    Lane4::splat_f32(a.2),
                    Lane4::splat_f32(a.2),
                    Lane4::splat_f32(b.2),
                    Lane4::splat_f32(b.2),
                ]);
                quad[3] = Lane16([
                    Lane4::splat_f32(a.3),
                    Lane4::splat_f32(a.3),
                    Lane4::splat_f32(b.3),
                    Lane4::splat_f32(b.3),
                ]);
            }
            return;
        }
    }
    fetch_float_instance_halves_slow(attrib, data, base_a, base_b, inputs);
}

/// Reads one component of a float attribute element into `out`.
#[inline(never)]
fn read_float_component_into(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    comp: usize,
    out: &mut f32,
) {
    let value = read_float_element_fast(attrib, data, base);
    *out = match comp {
        0 => value.0,
        1 => value.1,
        2 => value.2,
        _ => value.3,
    };
}

/// Slow path of `fetch_float_instance`: a batch spanning several instance runs.
#[inline(never)]
fn fetch_float_instance_runs(
    attrib: &ResolvedAttrib,
    data: &[u8],
    instances: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else { return };
    for comp in 0..4 {
        for q in 0..4 {
            let lane = q * 4;
            let mut values = [0.0f32; 4];
            for (offset, value) in values.iter_mut().enumerate() {
                let base = instance_base(attrib, instances[lane + offset]);
                read_float_component_into(attrib, data, base, comp, value);
            }
            quad[comp].0[q] = Lane4::from_f32s(values[0], values[1], values[2], values[3]);
        }
    }
}

/// Fetches a per-vertex float attribute with arbitrary lane indices.
#[inline(never)]
fn fetch_float_vertex_general(
    attrib: &ResolvedAttrib,
    data: &[u8],
    indices: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let bases = core::array::from_fn(|lane| {
        (indices[lane] as usize)
            .saturating_mul(attrib.stride)
            .saturating_add(attrib.offset)
    });
    write_float_lanes(attrib, data, &bases, inputs);
}

/// Fetches a per-vertex float attribute, one element per lane index.
fn fetch_float_vertex(
    attrib: &ResolvedAttrib,
    data: &[u8],
    indices: &[u32; 16],
    sequential: bool,
    halves: bool,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if sequential {
        if write_float_lanes_sequential(attrib, data, indices[0], inputs) {
            return;
        }
    } else if halves && write_float_lanes_halves(attrib, data, indices[0], indices[8], inputs) {
        return;
    }
    fetch_float_vertex_general(attrib, data, indices, inputs);
}

/// Reads one generic component through a pointer, keeping call results off the JIT stack.
#[inline(never)]
fn read_generic_component_into(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    comp: usize,
    out: &mut f32,
) {
    *out = generic_component(attrib, data, base, comp);
}

/// Fetches a per-instance non-float attribute, reading each run of equal instances once.
#[inline(never)]
fn fetch_generic_instance(
    attrib: &ResolvedAttrib,
    data: &[u8],
    instances: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let Some(&first) = instances.first() else { return };
    if instances.iter().all(|&instance| instance == first) {
        let base = instance_base(attrib, first);
        let mut values = [0.0f32; 4];
        for (comp, value) in values.iter_mut().enumerate() {
            read_generic_component_into(attrib, data, base, comp, value);
        }
        if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
            quad[0] = Lane16::splat_f32(values[0]);
            quad[1] = Lane16::splat_f32(values[1]);
            quad[2] = Lane16::splat_f32(values[2]);
            quad[3] = Lane16::splat_f32(values[3]);
        }
        return;
    }
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else { return };
    let mut values = [0.0f32; 16];
    for comp in 0..4 {
        for (lane, value) in values.iter_mut().enumerate() {
            let base = instance_base(attrib, instances[lane]);
            read_generic_component_into(attrib, data, base, comp, value);
        }
        quad[comp] = Lane16::from_array(values);
    }
}

/// Fetches a per-vertex non-float attribute with the same conversion as `read_attrib_component`.
#[inline(never)]
fn fetch_generic_vertex(
    attrib: &ResolvedAttrib,
    data: &[u8],
    indices: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let mut components = [[0.0f32; 16]; 4];
    for (lane, &vertex_index) in indices.iter().enumerate() {
        let base = (vertex_index as usize)
            .saturating_mul(attrib.stride)
            .saturating_add(attrib.offset);
        for (comp, values) in components.iter_mut().enumerate() {
            if let Some(entry) = values.get_mut(lane) {
                *entry = generic_component(attrib, data, base, comp);
            }
        }
    }
    if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
        quad[0] = Lane16::from_array(components[0]);
        quad[1] = Lane16::from_array(components[1]);
        quad[2] = Lane16::from_array(components[2]);
        quad[3] = Lane16::from_array(components[3]);
    }
}

/// Reads one generic component, returning the WebGL default for missing components.
fn generic_component(attrib: &ResolvedAttrib, data: &[u8], base: usize, comp: usize) -> f32 {
    if comp < attrib.size {
        if matches!(
            attrib.ty,
            constants::INT_2_10_10_10_REV | constants::UNSIGNED_INT_2_10_10_10_REV
        ) {
            return read_packed_attrib_component(
                data,
                base,
                attrib.ty,
                comp,
                attrib.normalized,
            );
        }
        read_attrib_component(
            data,
            base.saturating_add(comp * attrib.comp_size),
            attrib.ty,
            attrib.normalized,
        )
    } else if comp == 3 {
        1.0
    } else {
        0.0
    }
}

/// Empty sampler set for a vertex stage that declares no samplers, so a draw builds none.
static NO_SAMPLERS: BoundSamplers<'static> = BoundSamplers { units: [None; MAX_SAMPLERS] };

/// Runtime-indexed uniform-block sync dispatch, keeping `sync_uniform_blocks` outlined.
type SyncUniformBlocksFn = fn(&mut GlContext, u32);

fn sync_uniform_blocks_skip(_: &mut GlContext, _: u32) {}

const SYNC_UNIFORM_BLOCKS: [SyncUniformBlocksFn; 2] =
    [sync_uniform_blocks_skip, GlContext::sync_uniform_blocks];

/// Runtime-indexed specialization dispatch, keeping the cold compile path off draws.
type SelectFsVariantFn = fn(&mut GlContext, u32) -> Option<usize>;

fn select_fs_variant_skip(_: &mut GlContext, _: u32) -> Option<usize> {
    None
}

const SELECT_FS_VARIANT: [SelectFsVariantFn; 2] =
    [select_fs_variant_skip, GlContext::select_fs_variant];

/// Runtime-indexed clip-cache key dispatch, keeping `clip_cache_key` out of `draw_indices`.
type ClipCacheKeyFn = fn(
    &mut GlContext,
    u32,
    PrimitiveMode,
    &[u32],
    u32,
    u32,
    usize,
    bool,
    Option<u64>,
) -> Option<u128>;

#[allow(clippy::too_many_arguments)]
fn clip_cache_key_skip(
    _: &mut GlContext,
    _: u32,
    _: PrimitiveMode,
    _: &[u32],
    _: u32,
    _: u32,
    _: usize,
    _: bool,
    _: Option<u64>,
) -> Option<u128> {
    None
}

const CLIP_CACHE_KEY: [ClipCacheKeyFn; 2] =
    [clip_cache_key_skip, GlContext::clip_cache_key];

/// Immutable sampler sources one draw resolves a stage's linked sampler slots against.
struct SamplerSources<'a> {
    textures: &'a IdMap<Texture>,
    samplers: &'a IdMap<SamplerState>,
    bound_2d: &'a [u32; MAX_SAMPLERS],
    bound_array: &'a [u32; MAX_SAMPLERS],
    bound_3d: &'a [u32; MAX_SAMPLERS],
    bound_sampler: &'a [u32; MAX_SAMPLERS],
    nearest_mips: bool,
    webgl2: bool,
}

impl<'a> SamplerSources<'a> {
    /// Texture id bound to `target` on `unit`, as `GlContext::sampler_binding` resolves it.
    fn binding(&self, target: TextureTarget, unit: usize) -> u32 {
        match target {
            TextureTarget::Tex2DArray => self.bound_array[unit],
            TextureTarget::Tex3D => self.bound_3d[unit],
            TextureTarget::Tex2D | TextureTarget::CubeMap => self.bound_2d[unit],
        }
    }

    /// Binds one stage's linked sampler slots, skipping units with no complete texture.
    fn bind_stage(
        &self,
        slots: &[u8],
        targets: &[TextureTarget],
        units: &[u32; MAX_SAMPLERS],
        out: &mut BoundSamplers<'a>,
    ) {
        for (index, &slot) in slots.iter().enumerate() {
            let Some(&unit_value) = units.get(slot as usize) else { continue };
            let unit = unit_value as usize;
            if unit >= MAX_SAMPLERS {
                continue;
            }
            let target = targets.get(index).copied().unwrap_or(TextureTarget::Tex2D);
            let texture_id = self.binding(target, unit);
            if texture_id == 0 {
                continue;
            }
            let Some(texture) = self.textures.get(&texture_id) else { continue };
            let sampler_id = self.bound_sampler[unit];
            let mut effective = if sampler_id != 0 {
                self.samplers.get(&sampler_id).copied().unwrap_or(texture.sampler)
            } else {
                texture.sampler
            };
            // `balanced` lowers the sampler copy only: the stored state still reports the
            // spec-exact `LINEAR_MIPMAP_LINEAR` from `getTexParameter`, and a `LINEAR`
            // mip blend becomes a nearest-mip tap (4 taps instead of 8).
            if self.nearest_mips && effective.mip_filter == MipFilterMode::Linear {
                effective.mip_filter = MipFilterMode::Nearest;
            }
            // An incomplete texture samples `(0, 0, 0, 1)`, so leave its unit unbound.
            if !texture.is_complete_with_sampler(&effective, self.webgl2) {
                continue;
            }
            out.bind(slot, texture, effective);
        }
    }
}

/// Extracts one output slot's lane for one vertex, or a default value.
#[inline(always)]
fn lane_value(slot: Option<&Lane16>, quad: usize, lane: usize, default: f32) -> f32 {
    let Some(lane4) = slot.and_then(|lanes| lanes.0.get(quad)) else {
        return default;
    };
    let values = lane4.to_f32s();
    match lane {
        0 => values[0],
        1 => values[1],
        2 => values[2],
        _ => values[3],
    }
}

/// Outcode of one quad's clip lanes, SIMD on wasm and scalar elsewhere.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn clip_outcode_quad(clip: [Lane4; 4]) -> [u8; 4] {
    clip_outcode_lane4(clip[0], clip[1], clip[2], clip[3])
}

/// Outcode of one quad's clip lanes, SIMD on wasm and scalar elsewhere.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn clip_outcode_quad(clip: [Lane4; 4]) -> [u8; 4] {
    let x = clip[0].to_f32s();
    let y = clip[1].to_f32s();
    let z = clip[2].to_f32s();
    let w = clip[3].to_f32s();
    core::array::from_fn(|lane| clip_outcode(x[lane], y[lane], z[lane], w[lane]))
}

/// Writes outcodes for a short outcode slice, stopping when either side runs out.
#[inline(never)]
fn write_clip_outcodes_fallback(
    data: &[f32],
    stride: usize,
    codes: &mut [u8],
    written: usize,
) {
    for row_index in 0..written {
        let Some(dst) = codes.get_mut(row_index) else { break };
        let base = row_index.saturating_mul(stride);
        let Some(row) = data.get(base..base.saturating_add(stride)) else { break };
        let Some(&[x, y, z, w]) = row.get(..4) else { break };
        *dst = clip_outcode(x, y, z, w);
    }
}

/// Appends `batch_len` clip vertices with a runtime stride, transposing each quad.
#[inline(never)]
fn append_clip_vertices_stride(
    outputs: &[Lane16],
    batch_len: usize,
    out: &mut ClipVerts,
    mut outcodes: Option<&mut [u8]>,
) {
    let stride = out.stride();
    let written = batch_len.min(16);
    let out_vec = out.flat_mut();
    let start = out_vec.len();
    out_vec.resize(start + batch_len * stride, 0.0);
    let Some(vertices) = out_vec.get_mut(start..) else { return };
    let Some(slots) = outputs.get(..stride) else { return };
    let (column_groups, column_tail) = slots.as_chunks::<4>();
    let Some((first_group, rest_groups)) = column_groups.split_first() else { return };
    let full_quads = (written >> 2).min(4);
    let mut exact: Option<&mut [u8]> = None;
    let mut fallback: Option<&mut [u8]> = None;
    if let Some(codes) = outcodes.as_deref_mut() {
        if codes.len() >= written {
            exact = codes.get_mut(..written);
        } else {
            fallback = Some(codes);
        }
    }
    let (code_chunks, code_tail) = match exact {
        Some(exact) => exact.as_chunks_mut::<4>(),
        None => (&mut [][..], &mut [][..]),
    };
    let mut rows = vertices.chunks_exact_mut(stride);
    for quad in 0..full_quads {
        let (Some(r0), Some(r1), Some(r2), Some(r3)) =
            (rows.next(), rows.next(), rows.next(), rows.next())
        else {
            return;
        };
        let clip = [
            first_group[0].0[quad],
            first_group[1].0[quad],
            first_group[2].0[quad],
            first_group[3].0[quad],
        ];
        let (r0_chunks, r0_tail) = r0.as_chunks_mut::<4>();
        let (r1_chunks, r1_tail) = r1.as_chunks_mut::<4>();
        let (r2_chunks, r2_tail) = r2.as_chunks_mut::<4>();
        let (r3_chunks, r3_tail) = r3.as_chunks_mut::<4>();
        let rows4 = Lane4::transpose4(clip);
        if let Some(chunk) = r0_chunks.first_mut() {
            *chunk = rows4[0].to_f32s();
        }
        if let Some(chunk) = r1_chunks.first_mut() {
            *chunk = rows4[1].to_f32s();
        }
        if let Some(chunk) = r2_chunks.first_mut() {
            *chunk = rows4[2].to_f32s();
        }
        if let Some(chunk) = r3_chunks.first_mut() {
            *chunk = rows4[3].to_f32s();
        }
        for ((((group, c0), c1), c2), c3) in rest_groups
            .iter()
            .zip(r0_chunks.iter_mut().skip(1))
            .zip(r1_chunks.iter_mut().skip(1))
            .zip(r2_chunks.iter_mut().skip(1))
            .zip(r3_chunks.iter_mut().skip(1))
        {
            let rows4 = Lane4::transpose4([
                group[0].0[quad],
                group[1].0[quad],
                group[2].0[quad],
                group[3].0[quad],
            ]);
            *c0 = rows4[0].to_f32s();
            *c1 = rows4[1].to_f32s();
            *c2 = rows4[2].to_f32s();
            *c3 = rows4[3].to_f32s();
        }
        for ((((slot, t0), t1), t2), t3) in column_tail
            .iter()
            .zip(r0_tail.iter_mut())
            .zip(r1_tail.iter_mut())
            .zip(r2_tail.iter_mut())
            .zip(r3_tail.iter_mut())
        {
            let values = slot.0[quad].to_f32s();
            *t0 = values[0];
            *t1 = values[1];
            *t2 = values[2];
            *t3 = values[3];
        }
        if let Some(code) = code_chunks.get_mut(quad) {
            *code = clip_outcode_quad(clip);
        }
    }
    for lane in 0..written - full_quads * 4 {
        let Some(row) = rows.next() else { return };
        for (cell, slot) in row.iter_mut().zip(slots.iter()) {
            if let Some(&lane4) = slot.0.get(full_quads) {
                let values = lane4.to_f32s();
                *cell = match lane {
                    0 => values[0],
                    1 => values[1],
                    2 => values[2],
                    _ => values[3],
                };
            }
        }
        if let Some(code) = code_tail.get_mut(lane) {
            let Some(&[x, y, z, w]) = row.get(..4) else { continue };
            *code = clip_outcode(x, y, z, w);
        }
    }
    if let Some(codes) = fallback {
        write_clip_outcodes_fallback(vertices, stride, codes, written);
    }
}

/// Appends clip vertices when the stream stride does not match a fixed varying count.
#[inline(never)]
fn append_clip_vertices_runtime(
    outputs: &[Lane16],
    batch_len: usize,
    count: usize,
    out: &mut ClipVerts,
    mut outcodes: Option<&mut [u8]>,
) {
    let stride = out.stride();
    let written = batch_len.min(16);
    let out_vec = out.flat_mut();
    let start = out_vec.len();
    out_vec.resize(start + batch_len * stride, 0.0);
    let Some(vertices) = out_vec.get_mut(start..) else { return };
    let vary_limit = count.min(stride.saturating_sub(CLIP_HEADER_FLOATS));
    let clip_x = outputs.get(0);
    let clip_y = outputs.get(1);
    let clip_z = outputs.get(2);
    let clip_w = outputs.get(3);
    let point_slot = outputs.get(vert_out::POINT_SIZE as usize);
    let mut row_index = 0;
    while row_index < written {
        let Some(row) = vertices.get_mut(row_index * stride..row_index * stride + stride) else {
            break;
        };
        let quad = row_index >> 2;
        let lane = row_index & 3;
        if let Some(cell) = row.get_mut(0) {
            *cell = lane_value(clip_x, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(1) {
            *cell = lane_value(clip_y, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(2) {
            *cell = lane_value(clip_z, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(3) {
            *cell = lane_value(clip_w, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(4) {
            *cell = lane_value(point_slot, quad, lane, 1.0);
        }
        for index in 0..vary_limit {
            if let Some(cell) = row.get_mut(CLIP_HEADER_FLOATS + index) {
                *cell = lane_value(
                    outputs.get(vert_out::VARYING_BASE as usize + index),
                    quad,
                    lane,
                    0.0,
                );
            }
        }
        if let Some(codes) = outcodes.as_deref_mut() {
            if let Some(dst) = codes.get_mut(row_index) {
                *dst = clip_outcode(row[0], row[1], row[2], row[3]);
            }
        }
        row_index += 1;
    }
}

/// Appends `batch_len` compact clip vertices, transposing each output slot once per batch.
#[inline(never)]
fn append_clip_vertices(
    outputs: &[Lane16],
    batch_len: usize,
    varying_slots: usize,
    out: &mut ClipVerts,
    outcodes: Option<&mut [u8]>,
) {
    let stride = out.stride();
    if stride < CLIP_HEADER_FLOATS || batch_len == 0 {
        return;
    }
    let count = varying_slots.min(MAX_VARYING_SLOTS);
    if outputs.len() >= stride && stride == CLIP_HEADER_FLOATS + count {
        append_clip_vertices_stride(outputs, batch_len, out, outcodes);
        return;
    }
    append_clip_vertices_runtime(outputs, batch_len, count, out, outcodes);
}

/// Executes a folded vertex plan, outlined so `shade_batch` keeps no inlined plan frame.
#[inline(never)]
fn exec_vertex_plan(
    plan: &VsFastPlan,
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
) {
    plan.exec_16(inputs, outputs);
}

/// Builds the VM builtin table, returning zeros when the shader loads no builtin.
#[inline(never)]
fn build_vertex_builtins(
    lane_indices: &[u32; 16],
    lane_instances: &[u32; 16],
    active: bool,
) -> VertexBuiltins {
    if active {
        VertexBuiltins {
            vertex_id: Lane16::from_array(lane_indices.map(|index| index as f32)),
            instance_id: Lane16::from_array(lane_instances.map(|instance| instance as f32)),
        }
    } else {
        VertexBuiltins { vertex_id: Lane16::zero(), instance_id: Lane16::zero() }
    }
}

/// Executes one vertex batch through the shader VM, outlined so builtins stay off shade_batch.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn exec_vertex_vm(
    vm: &mut ShaderVm,
    shader: &CompiledShader,
    uniforms: &[f32],
    samplers: &BoundSamplers<'_>,
    lane_indices: &[u32; 16],
    lane_instances: &[u32; 16],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
) {
    let builtins =
        build_vertex_builtins(lane_indices, lane_instances, shader.reflection.builtin_mask != 0);
    type ExecVertex = fn(
        &mut ShaderVm,
        &CompiledShader,
        &[f32],
        &dyn crate::shader::ir::TextureSampler,
        &VertexBuiltins,
        &[Lane16],
        &mut [Lane16],
    );
    let exec: ExecVertex = core::hint::black_box(ShaderVm::exec_vertex);
    exec(vm, shader, uniforms, samplers, &builtins, inputs, outputs);
}

/// Runs one 16-lane vertex batch and appends its `batch_len` clip vertices.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn shade_batch(
    vm: &mut ShaderVm,
    per_vertex: &[ResolvedAttrib],
    per_instance: &[ResolvedAttrib],
    data_slices: &[&[u8]; MAX_VERTEX_ATTRIBS],
    shader: &CompiledShader,
    uniforms: &[f32],
    samplers: &BoundSamplers<'_>,
    plan: Option<&mut VsFastPlan>,
    lane_indices: &[u32; 16],
    lane_instances: &[u32; 16],
    runs: LaneRuns,
    batch_len: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
    varying_slots: usize,
    out: &mut ClipVerts,
    outcodes: Option<&mut [u8]>,
) {
    GlContext::fetch_attrib_inputs_instanced(
        per_vertex,
        per_instance,
        data_slices,
        lane_indices,
        lane_instances,
        runs,
        inputs,
    );
    match plan {
        Some(plan) => {
            // A `divisor > 0` attribute is one value per instance, so its coefficients fold
            // once per batch from the lanes already fetched above.
            plan.bind_lanes(inputs);
            exec_vertex_plan(plan, inputs, outputs);
        }
        None => {
            exec_vertex_vm(
                vm,
                shader,
                uniforms,
                samplers,
                lane_indices,
                lane_instances,
                inputs,
                outputs,
            );
        }
    }
    append_clip_vertices(outputs, batch_len, varying_slots, out, outcodes);
}

/// Stores a static draw's raw clip stream in the bounded clip cache.
#[inline(never)]
fn store_clip_cache_entry(
    clip_verts: &ClipVerts,
    cache: &mut StaticClipCache,
    key: u128,
    indices: &[u32],
) {
    let data = clip_verts.flat();
    let stride = clip_verts.stride();
    let count = data.len().checked_div(stride).unwrap_or(0);
    let mut frustum_reject = false;
    if stride >= CLIP_HEADER_FLOATS {
        for triangle in 0..count / 3 {
            let base = triangle * 3 * stride;
            let code0 = clip_outcode_at(data, base);
            if code0 != 0
                && code0
                    & clip_outcode_at(data, base + stride)
                    & clip_outcode_at(data, base + stride * 2)
                    != 0
            {
                frustum_reject = true;
                break;
            }
        }
    }
    let entry = ClipCacheEntry {
        key,
        clip: data.to_vec(),
        stride,
        indices: indices.to_vec(),
        frustum_reject,
        culled_key: None,
        culled: None,
    };
    cache.insert(entry);
}

/// Copies the stream a newly culled cache entry draws from into `clip_verts`, so the
/// scratch buffer matches the rejected stream uncached draws would produce.
#[inline(never)]
fn mirror_culled_scratch(
    clip_verts: &mut ClipVerts,
    entry: &ClipCacheEntry,
    stream: CachedClipStream,
    varying_slots: usize,
) {
    let data = match stream {
        CachedClipStream::Raw => entry.clip.as_slice(),
        CachedClipStream::Culled => entry.culled.as_deref().unwrap_or(entry.clip.as_slice()),
    };
    clip_verts.begin(varying_slots);
    clip_verts.flat_mut().extend_from_slice(data);
}

/// Culls a raw clip stream in place, mirroring the uncached triangle rejection.
fn reject_triangle_flat(data: &mut Vec<f32>, stride: usize, state: &DrawState, height: u32) {
    if stride < CLIP_HEADER_FLOATS || height == 0 {
        return;
    }
    let count = data.len() / stride;
    if state.cull_mode == CullMode::FrontAndBack
        || state.viewport.w <= 0
        || state.viewport.h <= 0
    {
        data.clear();
        return;
    }
    let total = (count / 3) * 3 * stride;
    let mut write = 0usize;
    let mut run_start = 0usize;
    for triangle in 0..count / 3 {
        let base = triangle * 3 * stride;
        let rejected = triangle_rejected_at(
            state,
            height as f32,
            data,
            base,
            base + stride,
            base + stride * 2,
        );
        if rejected {
            if run_start < base {
                if write != run_start {
                    data.copy_within(run_start..base, write);
                }
                write += base - run_start;
            }
            run_start = base + 3 * stride;
        }
    }
    if run_start < total {
        if write != run_start {
            data.copy_within(run_start..total, write);
        }
        write += total - run_start;
    }
    data.truncate(write);
}

/// Drops a scratch allocation that a one-off draw grew past the retain cap.
fn trim_scratch<T>(scratch: &mut Vec<T>) {
    if scratch.capacity().saturating_mul(size_of::<T>()) > MAX_RETAINED_SCRATCH_BYTES {
        scratch.clear();
        scratch.shrink_to_fit();
    }
}

/// Drops an oversized compact-vertex scratch, matching `trim_scratch` for `ClipVerts`.
fn trim_clip_verts(scratch: &mut ClipVerts) {
    if scratch.capacity_bytes() > MAX_RETAINED_SCRATCH_BYTES {
        scratch.clear();
        scratch.flat_mut().shrink_to_fit();
    }
}

/// Relative margin a frustum-plane test must clear, so f32 rounding in the projection cannot
/// turn an outside vertex into a pixel at the boundary.
const CLIP_REJECT_MARGIN: f32 = 1e-6;

/// One bit per frustum half-space this vertex is strictly outside of.
fn clip_outcode(x: f32, y: f32, z: f32, w: f32) -> u8 {
    let axis = |a: f32, b: f32| {
        let eps = -CLIP_REJECT_MARGIN * (a.abs() + b.abs());
        (a + b < eps, b - a < eps)
    };
    let (x0, x1) = axis(x, w);
    let (y0, y1) = axis(y, w);
    let (z0, z1) = axis(z, w);
    u8::from(x0)
        | (u8::from(x1) << 1)
        | (u8::from(y0) << 2)
        | (u8::from(y1) << 3)
        | (u8::from(z0) << 4)
        | (u8::from(z1) << 5)
}

/// Four lanes of `clip_outcode`, bit-identical to the scalar test.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn clip_outcode_lane4(x: Lane4, y: Lane4, z: Lane4, w: Lane4) -> [u8; 4] {
    let margin = Lane4::splat_f32(-CLIP_REJECT_MARGIN);
    let axis = |a: Lane4, b: Lane4| {
        let eps = a.abs().add(b.abs()).mul(margin);
        (a.add(b).lt(eps).bitmask(), b.sub(a).lt(eps).bitmask())
    };
    let (x0, x1) = axis(x, w);
    let (y0, y1) = axis(y, w);
    let (z0, z1) = axis(z, w);
    (spread_lane_mask(x0)
        | (spread_lane_mask(x1) << 1)
        | (spread_lane_mask(y0) << 2)
        | (spread_lane_mask(y1) << 3)
        | (spread_lane_mask(z0) << 4)
        | (spread_lane_mask(z1) << 5))
        .to_le_bytes()
}

/// Moves lane `k` of a four-lane mask to bit 0 of byte `k`, leaving five spare bits per lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn spread_lane_mask(mask: u32) -> u32 {
    // The multiplier carries `2^(7 * k)`, so bit `k` lands on `8 * k`; the AND drops the
    // products of the other set bits.
    mask.wrapping_mul(0x0020_4081) & 0x0101_0101
}

/// Outcode of the four clip floats at `at`, or 0 when the slice is short.
#[inline]
fn clip_outcode_at(data: &[f32], at: usize) -> u8 {
    match data.get(at..at + 4) {
        Some(&[x, y, z, w]) => clip_outcode(x, y, z, w),
        _ => 0,
    }
}

/// Outcode of one clip row; every clip stride carries the four clip floats.
#[inline]
fn clip_outcode_row<const STRIDE: usize>(row: &[f32; STRIDE]) -> u8 {
    const { assert!(STRIDE >= 4) };
    clip_outcode(row[0], row[1], row[2], row[3])
}

/// Computes the outcode of every unique vertex of one instance into `codes`.
#[inline]
fn fill_vertex_outcodes(
    flat: &[f32],
    base_vertex: usize,
    stride: usize,
    codes: &mut [u8],
) {
    for (vertex, code) in codes.iter_mut().enumerate() {
        *code = clip_outcode_at(flat, (base_vertex + vertex) * stride);
    }
}

/// True when the triangle is dropped, using outcodes already computed for its vertices.
#[inline]
fn triangle_rejected_codes(
    state: &DrawState,
    height: f32,
    data: &[f32],
    at0: usize,
    at1: usize,
    at2: usize,
    code0: u8,
    code1: u8,
    code2: u8,
) -> bool {
    if code0 & code1 & code2 != 0 {
        return true;
    }
    state.cull_mode != CullMode::None && triangle_culled_at(state, height, data, at0, at1, at2)
}

/// Culls a triangle whose three vertices share no outside half-space, matching the rasterizer's
/// projected winding test. A triangle with any vertex at or behind the eye is kept.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn triangle_culled_at(
    state: &DrawState,
    height: f32,
    data: &[f32],
    at0: usize,
    at1: usize,
    at2: usize,
) -> bool {
    let viewport = state.viewport;
    let mut screen = [[0.0f32; 2]; 3];
    for (corner, out) in screen.iter_mut().enumerate() {
        let at = match corner {
            0 => at0,
            1 => at1,
            _ => at2,
        };
        let Some(&[px, py, _, pw]) = data.get(at..at + 4) else { return false };
        // A vertex at or behind the eye has no meaningful projected winding.
        if !(pw > 0.0) {
            return false;
        }
        let inv_w = 1.0 / pw;
        let nx = px * inv_w;
        let ny = py * inv_w;
        out[0] = viewport.x as f32 + (nx * 0.5 + 0.5) * viewport.w as f32;
        out[1] = height - (viewport.y as f32 + (ny * 0.5 + 0.5) * viewport.h as f32);
    }
    // f64 differences, as in the rasterizer: near-eye `w` overflows f32 products.
    let area = (screen[1][0] as f64 - screen[0][0] as f64)
        * (screen[2][1] as f64 - screen[0][1] as f64)
        - (screen[1][1] as f64 - screen[0][1] as f64)
            * (screen[2][0] as f64 - screen[0][0] as f64);
    if !area.is_finite() || area == 0.0 {
        // The rasterizer drops a zero-area triangle for every winding, so rejecting here
        // would only change which stage drops it. Leave it, keeping the tests' vertex
        // count a property of the draw rather than of its geometry.
        return false;
    }
    let front = match state.front_face {
        FrontFace::Ccw => area < 0.0,
        FrontFace::Cw => area > 0.0,
    };
    match state.cull_mode {
        CullMode::None => false,
        CullMode::Front => front,
        CullMode::Back => !front,
        CullMode::FrontAndBack => true,
    }
}

/// Cull plan fused into triangle expansion, matching `reject_triangle_verts`.
#[derive(Clone, Copy)]
enum TriangleCull<'a> {
    /// No rejection: keep every vertex, including trailing partial primitives.
    None,
    /// Drop the whole draw: culling removes every triangle.
    RejectAll,
    /// Reject individual triangles with the same frustum and winding tests.
    Test { state: &'a DrawState, height: f32 },
}

impl<'a> TriangleCull<'a> {
    /// Selects the culling `reject_triangle_verts` would apply at this stride and height.
    fn for_draw(state: &'a DrawState, height: u32, stride: usize) -> Self {
        if stride < CLIP_HEADER_FLOATS || height == 0 {
            return Self::None;
        }
        if state.cull_mode == CullMode::FrontAndBack
            || state.viewport.w <= 0
            || state.viewport.h <= 0
        {
            return Self::RejectAll;
        }
        Self::Test { state, height: height as f32 }
    }
}

/// True when the triangle at `at0..at2` is dropped by the same tests as `reject_triangle_verts`.
#[inline]
fn triangle_rejected_at(
    state: &DrawState,
    height: f32,
    data: &[f32],
    at0: usize,
    at1: usize,
    at2: usize,
) -> bool {
    let code0 = clip_outcode_at(data, at0);
    if code0 != 0 {
        let code1 = clip_outcode_at(data, at1);
        if code1 != 0 {
            let code2 = clip_outcode_at(data, at2);
            if code0 & code1 & code2 != 0 {
                return true;
            }
        }
    }
    state.cull_mode != CullMode::None && triangle_culled_at(state, height, data, at0, at1, at2)
}

/// Yields the next `(start, end)` chunk of `len` indices and advances `off` past it.
/// Triangles, lines and points advance by whole primitives; a strip overlaps the boundary
/// vertices so topology and winding carry over, and a fan or loop is never split.
fn next_draw_chunk(
    primitive: PrimitiveMode,
    len: usize,
    chunk: usize,
    off: &mut usize,
) -> Option<(usize, usize)> {
    let start = *off;
    if start >= len {
        return None;
    }
    let end = match primitive {
        PrimitiveMode::Triangles | PrimitiveMode::Lines | PrimitiveMode::Points => {
            let stride = match primitive {
                PrimitiveMode::Triangles => 3,
                PrimitiveMode::Lines => 2,
                _ => 1,
            };
            let valid = (len / stride) * stride;
            if start >= valid {
                *off = len;
                return None;
            }
            (start + (chunk / stride).max(1) * stride).min(valid)
        }
        // An even advance keeps every chunk's first triangle on the original parity.
        PrimitiveMode::TriangleStrip => (start + (chunk.saturating_sub(2) & !1).max(2) + 2).min(len),
        PrimitiveMode::LineStrip => (start + chunk.saturating_sub(1).max(1) + 1).min(len),
        PrimitiveMode::TriangleFan | PrimitiveMode::LineLoop => len,
    };
    *off = if end >= len {
        len
    } else {
        match primitive {
            PrimitiveMode::TriangleStrip => end - 2,
            PrimitiveMode::LineStrip => end - 1,
            _ => end,
        }
    };
    Some((start, end))
}

/// Compacts the raw vertices appended since `finalized`, dropping rejected triangles and
/// leaving at most two trailing vertices for the next batch.
fn cull_triangle_batch(out: &mut ClipVerts, cull: TriangleCull<'_>, finalized: &mut usize) {
    let TriangleCull::Test { state, height } = cull else { return };
    let stride = out.stride();
    if stride < CLIP_HEADER_FLOATS {
        return;
    }
    let data = out.flat_mut();
    let start = *finalized / stride;
    let total = data.len() / stride;
    let avail = total.saturating_sub(start);
    let triangles = avail / 3;
    let mut write = start;
    for tri in 0..triangles {
        let base = start + tri * 3;
        let at0 = base * stride;
        let at1 = at0 + stride;
        let at2 = at1 + stride;
        if triangle_rejected_at(state, height, data, at0, at1, at2) {
            continue;
        }
        let write_at = write * stride;
        if write != base {
            data.copy_within(at0..at0 + 3 * stride, write_at);
        }
        write += 3;
    }
    let leftover = avail - triangles * 3;
    let tail = (start + triangles * 3) * stride;
    let tail_write = write * stride;
    if leftover > 0 && tail_write != tail {
        data.copy_within(tail..tail + leftover * stride, tail_write);
    }
    write += leftover;
    data.truncate(write * stride);
    *finalized = (write - leftover) * stride;
}

/// Shades `group` consecutive instances over one shared vertex list, packing up to 16
/// `(vertex, instance)` lanes per run. Used for raw indices and for deduped unique vertices.
/// The plan is reborrowed per batch, which is `Option::as_deref_mut` on the same type.
#[allow(clippy::too_many_arguments, clippy::needless_option_as_deref)]
/// Takes the next `len` outcode bytes from a rolling slice, leaving the rest for later batches.
fn take_outcode_slice<'a>(outcodes: &'a mut Option<&mut [u8]>, len: usize) -> Option<&'a mut [u8]> {
    let slice = outcodes.take()?;
    if slice.len() < len {
        return None;
    }
    let (head, tail) = slice.split_at_mut(len);
    *outcodes = Some(tail);
    Some(head)
}

/// Classifies the lane runs of a periodic index stream once per pattern, not once per batch.
/// A batch reads the 16 lanes at global lane `16 * batch` of `vertices` repeated, so the lane
/// indices repeat with period `len / gcd(len, 16)`. Only full batches of a stream that repeats
/// within `MAX_LANE_PATTERNS` are cached; the padded tail batch is classified directly.
struct LanePattern {
    period: usize,
    seen: usize,
    runs: [LaneRuns; MAX_LANE_PATTERNS],
}

/// Lane patterns one instanced draw caches, enough for the small meshes that dominate draws.
const MAX_LANE_PATTERNS: usize = 16;

impl LanePattern {
    fn new(len: usize, group: u32) -> Self {
        let periodic = len > 0 && (len as u64).saturating_mul(u64::from(group)) % 16 == 0;
        let period = if periodic {
            (1..=MAX_LANE_PATTERNS)
                .find(|period| (period * 16) % len == 0)
                .unwrap_or(0)
        } else {
            0
        };
        Self { period, seen: 0, runs: [LaneRuns::GENERAL; MAX_LANE_PATTERNS] }
    }

    /// Runs of the next full batch, classified the first time its pattern comes round.
    fn classify(&mut self, indices: &[u32; 16]) -> LaneRuns {
        if self.period == 0 {
            return LaneRuns::classify(indices);
        }
        let slot = self.seen % self.period;
        if self.seen < self.period {
            if let Some(runs) = self.runs.get_mut(slot) {
                *runs = LaneRuns::classify(indices);
            }
        }
        self.seen = self.seen.saturating_add(1);
        self.runs.get(slot).copied().unwrap_or_else(|| LaneRuns::classify(indices))
    }
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn shade_packed_instances(
    vm: &mut ShaderVm,
    per_vertex: &[ResolvedAttrib],
    per_instance: &[ResolvedAttrib],
    data_slices: &[&[u8]; MAX_VERTEX_ATTRIBS],
    shader: &CompiledShader,
    uniforms: &[f32],
    samplers: &BoundSamplers<'_>,
    mut plan: Option<&mut VsFastPlan>,
    vertices: &[u32],
    first_instance: u32,
    group: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
    varying_slots: usize,
    out: &mut ClipVerts,
    cull: TriangleCull<'_>,
    mut outcodes: Option<&mut [u8]>,
) -> u32 {
    let mut lane_indices = [0u32; 16];
    let mut lane_instances = [0u32; 16];
    let mut filled = 0usize;
    let mut batches = 0u32;
    let mut finalized = 0usize;
    let mut pattern = LanePattern::new(vertices.len(), group);
    for k in 0..group {
        let instance_id = first_instance.wrapping_add(k);
        let mut offset = 0;
        while offset < vertices.len() {
            let take = (16 - filled).min(vertices.len() - offset);
            let slice = vertices.get(offset..offset.saturating_add(take)).unwrap_or(&[]);
            let end = filled + slice.len();
            if let Some(lane_idx) = lane_indices.get_mut(filled..end) {
                if let Some(lane_ins) = lane_instances.get_mut(filled..end) {
                    for ((idx, inst), &index) in
                        lane_idx.iter_mut().zip(lane_ins.iter_mut()).zip(slice.iter())
                    {
                        *idx = index;
                        *inst = instance_id;
                    }
                }
            }
            filled = end;
            offset += take;
            if filled == 16 {
                let runs = pattern.classify(&lane_indices);
                shade_batch(
                    vm,
                    per_vertex,
                    per_instance,
                    data_slices,
                    shader,
                    uniforms,
                    samplers,
                    plan.as_deref_mut(),
                    &lane_indices,
                    &lane_instances,
                    runs,
                    16,
                    inputs,
                    outputs,
                    varying_slots,
                    out,
                    take_outcode_slice(&mut outcodes, 16),
                );
                if matches!(cull, TriangleCull::Test { .. }) {
                    cull_triangle_batch(out, cull, &mut finalized);
                }
                batches = batches.wrapping_add(1);
                filled = 0;
            }
        }
    }
    if filled > 0 {
        let last = filled.saturating_sub(1);
        let last_index = lane_indices.get(last).copied().unwrap_or(0);
        let last_instance = lane_instances.get(last).copied().unwrap_or(0);
        if let Some(tail) = lane_indices.get_mut(filled..) {
            tail.fill(last_index);
        }
        if let Some(tail) = lane_instances.get_mut(filled..) {
            tail.fill(last_instance);
        }
        shade_batch(
            vm,
            per_vertex,
            per_instance,
            data_slices,
            shader,
            uniforms,
            samplers,
            plan.as_deref_mut(),
            &lane_indices,
            &lane_instances,
            // The padded tail is not part of the periodic stream, so classify it directly.
            LaneRuns::classify(&lane_indices),
            filled,
            inputs,
            outputs,
            varying_slots,
            out,
            take_outcode_slice(&mut outcodes, filled),
        );
        if matches!(cull, TriangleCull::Test { .. }) {
            cull_triangle_batch(out, cull, &mut finalized);
        }
        batches = batches.wrapping_add(1);
    }
    if matches!(cull, TriangleCull::Test { .. }) {
        out.flat_mut().truncate(finalized);
    }
    batches
}

/// Maps a GL internal format (falling back to the client format) to storage.
fn internal_tex_format(internal_fmt: u32, format: u32) -> TexFormat {
    if let Some(fmt) = TexFormat::from_gl(internal_fmt) {
        return fmt;
    }
    // Unsized legacy formats are not in `TexFormat::from_gl`; map them to their storage.
    match internal_fmt {
        constants::RED => TexFormat::R8,
        constants::RG => TexFormat::Rg8,
        constants::RGB => TexFormat::Rgb8,
        constants::RGBA => TexFormat::Rgba8,
        constants::ALPHA => TexFormat::Alpha8,
        constants::LUMINANCE => TexFormat::Luminance8,
        constants::LUMINANCE_ALPHA => TexFormat::LuminanceAlpha8,
        constants::DEPTH_COMPONENT => TexFormat::Depth32F,
        constants::DEPTH_STENCIL => TexFormat::Depth24Stencil8,
        _ => TexFormat::from_gl(format).unwrap_or(TexFormat::Rgba8),
    }
}

/// Builds the per-location table and the packed name slab a linked program retains.
#[inline(never)]
fn build_locations(compiled: &CompiledProgram) -> (Vec<UniformLocationEntry>, StringSlab) {
    let mut locations = Vec::new();
    let mut names: Vec<(String, i32)> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    for uniform in &compiled.uniforms {
        if let Some(block) = &uniform.block_name {
            if !blocks.iter().any(|name| name == block) {
                blocks.push(block.clone());
            }
            // WebGL 2 returns `null` for named uniform-block members.
            continue;
        }
        let array_len = uniform.array_len.max(1) as usize;
        let scalar = uniform.ty.scalar_count();
        let stride = if uniform.array_stride > 0 {
            uniform.array_stride as usize
        } else {
            scalar
        };
        for index in 0..array_len {
            let delta = (index * stride) as u16;
            let is_sampler = uniform.ty.is_sampler();
            let is_bool = is_bool_type(uniform.ty);
            let entry = UniformLocationEntry {
                vs_offset: if is_sampler {
                    None
                } else {
                    uniform.vs_offset.map(|offset| offset + delta)
                },
                fs_offset: if is_sampler {
                    None
                } else {
                    uniform.fs_offset.map(|offset| offset + delta)
                },
                remaining: (array_len - index) * scalar,
                is_sampler,
                is_bool,
                ty: uniform.ty,
                vs_sampler_slot: if is_sampler {
                    uniform.vs_sampler.map(|slot| slot.wrapping_add(index as u8))
                } else {
                    None
                },
                fs_sampler_slot: if is_sampler {
                    uniform.fs_sampler.map(|slot| slot.wrapping_add(index as u8))
                } else {
                    None
                },
            };
            let location = locations.len() as i32;
            if uniform.is_array || array_len > 1 {
                names.push((format!("{}[{}]", uniform.name, index), location));
                if index == 0 {
                    // WebGL resolves the bare array name and `name[0]` to element zero.
                    names.push((uniform.name.clone(), location));
                }
            } else {
                names.push((uniform.name.clone(), location));
            }
            locations.push(entry);
        }
    }
    (locations, StringSlab::build(names, blocks))
}

/// Collects the distinct slots one stage reads, in location order, with their linked targets.
#[inline(never)]
fn collect_stage_slots(
    locations: &[UniformLocationEntry],
    targets: &[TextureTarget; MAX_SAMPLERS],
    slot_of: impl Fn(&UniformLocationEntry) -> Option<u8>,
) -> (Vec<u8>, Vec<TextureTarget>) {
    let mut slots: Vec<u8> = Vec::new();
    let mut resolved: Vec<TextureTarget> = Vec::new();
    for entry in locations {
        let Some(slot) = slot_of(entry) else { continue };
        if slots.contains(&slot) {
            continue;
        }
        slots.push(slot);
        resolved.push(targets.get(slot as usize).copied().unwrap_or(TextureTarget::Tex2D));
    }
    (slots, resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        uniform mat4 u_mvp;
        uniform float u_weights[4];
        struct Light { vec3 pos; vec3 color; };
        uniform Light u_light;
        varying vec2 v_uv;
        void main() {
            v_uv = a_pos.xy;
            vec4 p = u_mvp * vec4(a_pos + u_light.pos * 0.0, 1.0);
            p.x += u_weights[0] * 0.0;
            gl_Position = p;
        }
    "#;

    const FS: &str = r#"
        precision mediump float;
        varying vec2 v_uv;
        uniform vec4 u_tint;
        void main() { gl_FragColor = vec4(v_uv, 0.0, 1.0) * u_tint; }
    "#;

    fn context(api: GlApi) -> GlContext {
        GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            api,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context")
    }

    /// Test-only scan of the object graph, used to prove the O(1) counter stays exact.
    fn scan_memory(ctx: &GlContext) -> usize {
        let mut total = ctx.default_target.byte_size();
        total += ctx.buffers.values().map(buffer_bytes).sum::<usize>();
        total += ctx.textures.values().map(texture_bytes).sum::<usize>();
        total += ctx.texture_zero_levels.len() * TEXTURE_ZERO_ENTRY_BYTES;
        total += ctx.renderbuffers.values().map(renderbuffer_bytes).sum::<usize>();
        total += ctx.framebuffers.values().map(framebuffer_bytes).sum::<usize>();
        total += ctx.shaders.values().map(shader_bytes).sum::<usize>();
        total += ctx.programs.values().map(|program| program_bytes(program)).sum::<usize>();
        total += ctx.vaos.len() * size_of::<VertexArray>();
        total += ctx.samplers.len() * size_of::<SamplerState>();
        total
    }

    /// `link_program` recognizes the fragment kernel once, so no draw re-runs recognition.
    #[test]
    fn link_program_caches_the_fast_kernel() {
        const VS_TEX: &str = r#"
        precision highp float;
        attribute vec2 a_pos;
        attribute vec2 a_uv;
        varying vec2 v_uv;
        void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
        "#;
        const FS_TEX: &str = r#"
        precision highp float;
        uniform sampler2D u_tex;
        uniform vec4 u_tint;
        varying vec2 v_uv;
        void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
        "#;
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(&mut ctx, VS_TEX, FS_TEX);
        let cached = ctx.programs.get(&prog).and_then(|p| p.fast_kernel.as_deref().copied());
        assert!(
            matches!(cached, Some(NativeFragKernel::TexturedModulated { .. })),
            "cached kernel: {cached:?}"
        );
        // Discard shaders cache a Micro tape so alpha cutouts skip the VM.
        const FS_DISCARD: &str = r#"
        precision highp float;
        varying vec2 v_uv;
        void main() { if (v_uv.x < 0.5) discard; gl_FragColor = vec4(v_uv, 0.0, 1.0); }
        "#;
        let discard = link(&mut ctx, VS_TEX, FS_DISCARD);
        let discard_kernel =
            ctx.programs.get(&discard).and_then(|p| p.fast_kernel.as_deref().copied());
        assert!(
            matches!(discard_kernel, Some(NativeFragKernel::Micro(_)))
                && discard_kernel.is_some_and(|k| k.uses_discard()),
            "cached discard kernel: {discard_kernel:?}"
        );
        // Negative control: a gl_FragCoord discard body stays on the VM.
        const FS_BUILTIN_DISCARD: &str = r#"
        precision highp float;
        void main() { if (gl_FragCoord.x < 0.5) discard; gl_FragColor = vec4(1.0); }
        "#;
        let builtin_discard = link(&mut ctx, VS_TEX, FS_BUILTIN_DISCARD);
        assert_eq!(
            ctx.programs.get(&builtin_discard).and_then(|p| p.fast_kernel.as_deref().copied()),
            None
        );
    }

    const FOG_VS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec3 v_world;
void main() { v_world = vec3(a_pos, 1.0); gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FOG_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_world;
uniform float u_useFog;
uniform vec3 u_fogColor;
out vec4 fragColor;
void main() {
  vec3 color = vec3(0.25, 0.5, 0.75);
  if (u_useFog > 0.5) {
    float d = length(v_world);
    color = mix(color, u_fogColor, clamp(exp(-d), 0.0, 1.0));
  }
  fragColor = vec4(color, 1.0);
}
"#;

    /// Draws the fog program with `use_fog` and returns the centre pixel.
    fn draw_fog(ctx: &mut GlContext, prog: u32, use_fog: f32) -> [u8; 4] {
        let gate = ctx.get_uniform_location(prog, "u_useFog");
        let color = ctx.get_uniform_location(prog, "u_fogColor");
        ctx.uniform1f(gate, use_fog);
        ctx.uniform3f(color, 0.9, 0.2, 0.1);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        center_pixel(ctx)
    }

    /// Draws with the unspecialized fragment stage, proving a variant is bit-exact.
    fn draw_fog_base(ctx: &mut GlContext, prog: u32, use_fog: f32) -> [u8; 4] {
        let saved = std::mem::take(&mut ctx.programs.get_mut(&prog).expect("program").fs_branch_slots);
        let pixel = draw_fog(ctx, prog, use_fog);
        ctx.programs.get_mut(&prog).expect("program").fs_branch_slots = saved;
        pixel
    }

    #[test]
    fn draw_time_uniform_specialization_folds_a_fog_gate() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(&mut ctx, FOG_VS, FOG_FS);
        let program = ctx.programs.get(&prog).expect("program");
        assert_eq!(program.fs_branch_slots.len(), 1, "the `if` gate is the one slot");
        assert!(program.fs_spec_source.is_some(), "the gate keeps the post-link fragment IR");
        assert!(program.fs_spec_cache.is_empty(), "linking compiles no variant");
        let base_ops = program.compiled.as_ref().expect("compiled").fs.op_count();

        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        let fog_off = draw_fog(&mut ctx, prog, 0.0);
        let program = ctx.programs.get(&prog).expect("program");
        assert_eq!(program.fs_spec_cache.len(), 1, "the off gate compiles one variant");
        let off_ops = program.fs_spec_cache[0].program.fs.op_count();
        assert!(off_ops < base_ops, "fog off keeps {off_ops} ops of {base_ops}");
        assert_eq!(fog_off, draw_fog_base(&mut ctx, prog, 0.0), "fog off is bit-exact");

        let fog_on = draw_fog(&mut ctx, prog, 1.0);
        let program = ctx.programs.get(&prog).expect("program");
        assert_eq!(program.fs_spec_cache.len(), 2, "the on gate compiles a second variant");
        assert_ne!(fog_on, fog_off, "the fogged color differs from the plain color");
        assert_eq!(fog_on, draw_fog_base(&mut ctx, prog, 1.0), "fog on is bit-exact");

        // Negative control: a uniform that takes many values fills the cache once, then the
        // draw falls back to the base stage instead of recompiling on every value.
        for value in [0.0f32, 0.25, 0.5, 0.75, 0.9, 1.0] {
            let want = draw_fog_base(&mut ctx, prog, value);
            let got = draw_fog(&mut ctx, prog, value);
            assert_eq!(got, want, "u_useFog={value} is bit-exact");
            let cached = ctx.programs.get(&prog).expect("program").fs_spec_cache.len();
            assert!(cached <= MAX_FS_SPEC_VARIANTS, "cache grew to {cached}");
        }
        assert_eq!(
            ctx.programs.get(&prog).expect("program").fs_spec_cache.len(),
            MAX_FS_SPEC_VARIANTS,
            "six values fill the four-entry cache and stop there"
        );
        assert_eq!(
            ctx.memory_used_bytes(),
            scan_memory(&ctx),
            "each cached variant is priced into the budget"
        );
        // A uniform that never gates control flow retains no IR, so its draw pays nothing.
        let plain = link(&mut ctx, FOG_VS, "#version 300 es\nprecision highp float;\nin vec3 v_world;\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(v_world*0.0,1.0);}");
        let plain_program = ctx.programs.get(&plain).expect("program");
        assert!(plain_program.fs_branch_slots.is_empty());
        assert!(plain_program.fs_spec_source.is_none());
        // Negative control: a gate on a UBO member is copied at draw time, so it is never
        // specialized; only default-block uniforms are exact.
        let blocked = link(
            &mut ctx,
            FOG_VS,
            "#version 300 es\nprecision highp float;\nin vec3 v_world;\n\
             uniform Block { float u_useFog; };\nout vec4 fragColor;\n\
             void main(){vec3 c=vec3(0.25);if(u_useFog>0.5){c=vec3(0.9);}fragColor=vec4(c,1.0);}",
        );
        let blocked_program = ctx.programs.get(&blocked).expect("program");
        assert!(blocked_program.fs_branch_slots.is_empty(), "a UBO member is copied per draw");
        assert!(blocked_program.fs_spec_source.is_none());
    }

    #[test]
    fn pruned_varyings_still_draw_exact_depth() {
        const VS_MANY: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec2 v_uv;
out vec3 v_color;
out vec4 v_world;
void main() {
  v_uv = a_pos * 0.5 + 0.5;
  v_color = vec3(a_pos, 1.0);
  v_world = vec4(a_pos, 0.5, 1.0);
  gl_Position = vec4(a_pos, 0.5, 1.0);
}
"#;
        const FS_DEPTH_ONLY: &str = "#version 300 es\nprecision highp float;\n\
             out vec4 fragColor;\nvoid main(){}\n";
        const FS_READS_ALL: &str = r#"#version 300 es
precision highp float;
in vec2 v_uv;
in vec3 v_color;
in vec4 v_world;
out vec4 fragColor;
void main() { fragColor = vec4(v_uv, v_color.x, v_world.w) + v_world * 0.0; }
"#;
        let mut ctx = context(GlApi::WebGl2);
        let depth_only = link(&mut ctx, VS_MANY, FS_DEPTH_ONLY);
        let reads_all = link(&mut ctx, VS_MANY, FS_READS_ALL);
        let pruned = ctx.programs.get(&depth_only).expect("program").compiled.clone().expect("compiled");
        assert_eq!(pruned.total_varying_slots, 0, "no fragment load reads a varying");
        assert!(pruned.varyings.is_empty(), "unread varyings are dropped");
        let kept = ctx.programs.get(&reads_all).expect("program").compiled.clone().expect("compiled");
        assert!(kept.total_varying_slots > 0, "a read varying survives");

        let depth = depth_texture(&mut ctx);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::TEXTURE_2D,
            depth,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        ctx.enable(constants::DEPTH_TEST);
        ctx.depth_func(constants::LESS);
        let center = 4 * 8 + 4;
        let mut pixels = vec![0.0f32; 8 * 8];
        let mut draw_depth = |prog: u32, pixels: &mut Vec<f32>| {
            ctx.use_program(prog);
            ctx.clear_depth(1.0);
            ctx.clear(constants::DEPTH_BUFFER_BIT);
            ctx.draw_arrays(constants::TRIANGLES, 0, 3);
            assert_eq!(ctx.get_error(), constants::NO_ERROR);
            ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
            ctx.sync_framebuffer(fbo);
            pixels.fill(0.0);
            assert!(ctx
                .textures
                .get(&depth)
                .expect("depth texture")
                .copy_level_depth_f32(0, 0, pixels));
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        };
        draw_depth(depth_only, &mut pixels);
        let pruned_depth = pixels[center];
        draw_depth(reads_all, &mut pixels);
        let kept_depth = pixels[center];
        assert_eq!(
            pruned_depth.to_bits(),
            kept_depth.to_bits(),
            "pruning the varyings must not move the depth: {pruned_depth} vs {kept_depth}"
        );
        assert!(
            (pruned_depth - 0.75).abs() < 1e-6,
            "z=0.5 maps to window depth 0.75, got {pruned_depth}"
        );
    }

    fn link(ctx: &mut GlContext, vs_src: &str, fs_src: &str) -> u32 {
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, vs_src);
        assert!(ctx.compile_shader(vs), "vertex log: {}", ctx.get_shader_info_log(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, fs_src);
        assert!(ctx.compile_shader(fs), "fragment log: {}", ctx.get_shader_info_log(fs));
        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        assert!(ctx.link_program(prog), "link log: {}", ctx.get_program_info_log(prog));
        prog
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    fn resolve_for_test<'a>(
        ctx: &'a GlContext,
        vao: &VertexArray,
        active: &[(u32, u32)],
    ) -> (Vec<ResolvedAttrib>, Vec<ResolvedAttrib>, [&'a [u8]; MAX_VERTEX_ATTRIBS]) {
        let mut per_vertex = vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS];
        let mut per_instance = vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS];
        let mut data_slices: [&'a [u8]; MAX_VERTEX_ATTRIBS] = [&[]; MAX_VERTEX_ATTRIBS];
        let (vertex_count, instance_count) = GlContext::resolve_active_attribs(
            &ctx.buffers,
            vao,
            active,
            &mut per_vertex,
            &mut per_instance,
            &mut data_slices,
        )
        .expect("buffers present");
        per_vertex.truncate(vertex_count);
        per_instance.truncate(instance_count);
        (per_vertex, per_instance, data_slices)
    }

    #[test]
    fn compiles_links_reflects_and_reports_errors() {
        let mut ctx = context(GlApi::WebGl1);
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, VS);
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, FS);
        assert!(ctx.compile_shader(fs));

        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        ctx.bind_attrib_location(prog, 2, "a_pos");
        assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
        assert!(ctx.get_program_linked(prog));

        assert_eq!(ctx.get_attrib_location(prog, "a_pos"), 2);
        assert_eq!(ctx.get_attrib_location(prog, "missing"), -1);

        let mvp = ctx.get_uniform_location(prog, "u_mvp");
        assert!(mvp >= 0);
        let weights = ctx.get_uniform_location(prog, "u_weights");
        assert!(weights >= 0);
        assert_eq!(ctx.get_uniform_location(prog, "u_weights[0]"), weights);
        let weights2 = ctx.get_uniform_location(prog, "u_weights[2]");
        assert!(weights2 >= 0);
        assert_ne!(weights2, weights);
        assert!(ctx.get_uniform_location(prog, "u_light.pos") >= 0);
        assert!(ctx.get_uniform_location(prog, "u_light.color") >= 0);
        assert!(ctx.get_uniform_location(prog, "u_tint") >= 0);
        assert_eq!(ctx.get_uniform_location(prog, "nope"), -1);

        let attribs = ctx.get_active_attribs(prog);
        assert!(attribs.iter().any(|(name, size, ty)| name == "a_pos"
            && *size == 1
            && *ty == 0x8B51));
        let uniforms = ctx.get_active_uniforms(prog);
        assert!(uniforms.iter().any(|(name, _, ty)| name == "u_tint" && *ty == 0x8B52));
        assert!(uniforms.iter().any(|(name, size, _)| name == "u_weights[0]" && *size == 4));

        // Uniform setters write into the flat stage buffers.
        ctx.use_program(prog);
        ctx.uniform4f(ctx.get_uniform_location(prog, "u_tint"), 1.0, 0.5, 0.25, 1.0);
        ctx.uniform_matrix4fv(mvp, false, &[1.0; 16]);
        let program = ctx.programs.get(&prog).expect("program");
        let tint = program
            .compiled
            .as_ref()
            .expect("compiled")
            .uniforms
            .iter()
            .find(|u| u.name == "u_tint")
            .expect("u_tint");
        let offset = tint.fs_offset.expect("fs offset") as usize;
        assert_eq!(&program.fs_uniforms[offset..offset + 4], &[1.0, 0.5, 0.25, 1.0]);

        // Invalid enum, missing program, and compile/link failures.
        assert_eq!(ctx.create_shader(0x1234), 0);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

        ctx.bind_buffer(constants::ARRAY_BUFFER, 0);
        ctx.buffer_data(constants::ARRAY_BUFFER, &[1, 2, 3]);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

        ctx.use_program(0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

        let bad = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(bad, "void main( { gl_FragColor = vec4(1.0); }");
        assert!(!ctx.compile_shader(bad));
        assert!(!ctx.get_shader_info_log(bad).is_empty());
        assert!(!ctx.get_shader_compiled(bad));

        let incomplete = ctx.create_program();
        ctx.attach_shader(incomplete, vs);
        assert!(!ctx.link_program(incomplete));
        assert!(!ctx.get_program_info_log(incomplete).is_empty());
    }

    #[test]
    fn length_one_array_uniforms_report_and_resolve_element_zero() {
        const ARRAY_VS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        let mut ctx = context(GlApi::WebGl2);
        let fs = r#"#version 300 es
precision highp float;
uniform sampler2D spotLightMap[1];
uniform mat4 spotLightMatrix[1];
uniform float plain;
uniform vec4 arr[3];
out vec4 fragColor;
void main(){
  vec4 p = spotLightMatrix[0] * vec4(1.0);
  fragColor = texture(spotLightMap[0], vec2(0.5)) + p + vec4(plain) + arr[2];
}
"#;
        let prog = link(&mut ctx, ARRAY_VS, fs);

        let uniforms = ctx.get_active_uniforms(prog);
        let active = |name: &str| uniforms.iter().find(|(n, _, _)| n == name);
        assert_eq!(active("spotLightMap[0]").map(|(_, size, _)| *size), Some(1));
        assert_eq!(active("spotLightMatrix[0]").map(|(_, size, _)| *size), Some(1));
        assert_eq!(active("arr[0]").map(|(_, size, _)| *size), Some(3));
        assert!(active("plain").is_some(), "a scalar keeps its bare name: {uniforms:?}");
        assert!(active("plain[0]").is_none(), "a scalar is never reported as an array");
        assert!(active("spotLightMap").is_none(), "an array is reported as `name[0]`");

        let map = ctx.get_uniform_location(prog, "spotLightMap");
        assert!(map >= 0);
        assert_eq!(ctx.get_uniform_location(prog, "spotLightMap[0]"), map);
        let matrix = ctx.get_uniform_location(prog, "spotLightMatrix[0]");
        assert!(matrix >= 0);
        assert_eq!(ctx.get_uniform_location(prog, "spotLightMatrix"), matrix);
        assert!(ctx.get_uniform_location(prog, "plain") >= 0);
        assert_eq!(ctx.get_uniform_location(prog, "plain[0]"), -1, "scalar[0] is not a name");
        let arr = ctx.get_uniform_location(prog, "arr");
        assert!(arr >= 0);
        assert_eq!(ctx.get_uniform_location(prog, "arr[0]"), arr);
        assert!(ctx.get_uniform_location(prog, "arr[1]") > arr);
        assert!(ctx.get_uniform_location(prog, "arr[2]") > arr);
        assert_eq!(ctx.get_uniform_location(prog, "arr[3]"), -1);

        ctx.use_program(prog);
        ctx.uniform_matrix4fv(matrix, false, &[1.0; 16]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "a 16-float matrix upload is clean");
    }

    #[test]
    fn length_one_struct_arrays_keep_their_field_names() {
        const STRUCT_VS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        let mut ctx = context(GlApi::WebGl2);
        let fs = r#"#version 300 es
precision highp float;
struct SpotLight { vec3 color; vec3 direction; };
uniform SpotLight spotLights[1];
out vec4 fragColor;
void main(){ fragColor = vec4(spotLights[0].color * spotLights[0].direction.x, 1.0); }
"#;
        let prog = link(&mut ctx, STRUCT_VS, fs);
        let uniforms = ctx.get_active_uniforms(prog);
        for want in ["spotLights[0].color", "spotLights[0].direction"] {
            assert!(
                uniforms.iter().any(|(name, size, _)| name == want && *size == 1),
                "missing {want}: {uniforms:?}"
            );
            assert!(ctx.get_uniform_location(prog, want) >= 0, "{want}");
        }
        assert!(
            uniforms.iter().all(|(name, _, _)| !name.contains("[0][0]") && !name.contains("color[0]")),
            "a struct field must not get a second `[0]`: {uniforms:?}"
        );
    }

    #[test]
    fn unpacks_vertex_attributes_of_every_type() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);

        let mut interleaved = Vec::new();
        interleaved.extend_from_slice(&1.0f32.to_le_bytes());
        interleaved.extend_from_slice(&2.0f32.to_le_bytes());
        interleaved.extend_from_slice(&3.0f32.to_le_bytes());
        interleaved.extend_from_slice(&[128u8, 255u8, 0, 0]);
        interleaved.extend_from_slice(&(-1i16).to_le_bytes());
        interleaved.extend_from_slice(&32767i16.to_le_bytes());
        interleaved.extend_from_slice(&4.0f32.to_le_bytes());
        interleaved.extend_from_slice(&5.0f32.to_le_bytes());
        interleaved.extend_from_slice(&6.0f32.to_le_bytes());
        interleaved.extend_from_slice(&[0u8, 64u8, 0, 0]);
        interleaved.extend_from_slice(&(-32768i16).to_le_bytes());
        interleaved.extend_from_slice(&0i16.to_le_bytes());

        let floats = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, floats);
        ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved);
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 20, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 2, constants::UNSIGNED_BYTE, true, 20, 12);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_pointer(2, 2, constants::SHORT, false, 20, 16);
        ctx.enable_vertex_attrib_array(2);
        ctx.vertex_attrib_4f(3, 7.0, 8.0, 9.0, 10.0);

        let halves = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, halves);
        let mut half_data = Vec::new();
        half_data.extend_from_slice(&0x3C00u16.to_le_bytes());
        half_data.extend_from_slice(&0x4000u16.to_le_bytes());
        ctx.buffer_data(constants::ARRAY_BUFFER, &half_data);
        ctx.vertex_attrib_pointer(4, 1, constants::HALF_FLOAT, false, 2, 0);
        ctx.enable_vertex_attrib_array(4);

        let instanced = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, instanced);
        let mut instance_data = Vec::new();
        for value in [10.0f32, 20.0, 30.0, 40.0] {
            instance_data.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &instance_data);
        ctx.vertex_attrib_pointer(5, 1, constants::FLOAT, false, 4, 0);
        ctx.enable_vertex_attrib_array(5);
        ctx.vertex_attrib_divisor(5, 2);

        let indices = [0u32, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1];
        let vao_copy = ctx.vaos.get(&vao).expect("vao").clone();
        let active_locs = [(0u32, 0u32), (1, 4), (2, 8), (3, 12), (4, 16), (5, 20)];
        let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        let (per_vertex, per_instance, data_slices) =
            resolve_for_test(&ctx, &vao_copy, &active_locs);
        GlContext::splat_generic_attribs(&per_vertex, &mut inputs);
        GlContext::splat_generic_attribs(&per_instance, &mut inputs);
        GlContext::fetch_attrib_inputs_instanced(
            &per_vertex,
            &per_instance,
            &data_slices,
            &indices,
            &[5u32; 16],
            LaneRuns::classify(&indices),
            &mut inputs,
        );

        let pos = inputs[0].to_array();
        assert!(close(pos[0], 1.0) && close(pos[1], 4.0));
        assert!(close(inputs[1].to_array()[0], 2.0));
        assert!(close(inputs[2].to_array()[1], 6.0));
        assert!(close(inputs[3].to_array()[0], 1.0));

        assert!(close(inputs[4].to_array()[0], 128.0 / 255.0));
        assert!(close(inputs[4].to_array()[1], 0.0));
        assert!(close(inputs[5].to_array()[0], 1.0));
        assert!(close(inputs[5].to_array()[1], 64.0 / 255.0));
        assert!(close(inputs[7].to_array()[0], 1.0));

        assert!(close(inputs[8].to_array()[0], -1.0));
        assert!(close(inputs[8].to_array()[1], -32768.0));
        assert!(close(inputs[9].to_array()[0], 32767.0));

        assert!(close(inputs[12].to_array()[0], 7.0));
        assert!(close(inputs[13].to_array()[0], 8.0));
        assert!(close(inputs[14].to_array()[0], 9.0));
        assert!(close(inputs[15].to_array()[0], 10.0));

        assert!(close(inputs[16].to_array()[0], 1.0));
        assert!(close(inputs[16].to_array()[1], 2.0));

        let instanced_values = inputs[20].to_array();
        assert!(instanced_values.iter().all(|value| close(*value, 30.0)));
    }

    fn fetch_attribs(
        ctx: &GlContext,
        vao: u32,
        active_locs: &[u32],
        indices: &[u32; 16],
        instances: &[u32; 16],
    ) -> [Lane16; MAX_ATTRIB_SLOTS] {
        let vao = ctx.vaos.get(&vao).expect("vao").clone();
        let active: Vec<(u32, u32)> =
            active_locs.iter().map(|&loc| (loc, loc * 4)).collect();
        let (per_vertex, per_instance, data_slices) = resolve_for_test(ctx, &vao, &active);
        let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        GlContext::splat_generic_attribs(&per_vertex, &mut inputs);
        GlContext::splat_generic_attribs(&per_instance, &mut inputs);
        GlContext::fetch_attrib_inputs_instanced(
            &per_vertex,
            &per_instance,
            &data_slices,
            indices,
            instances,
            LaneRuns::classify(indices),
            &mut inputs,
        );
        inputs
    }

    fn assert_lane(
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        slot: usize,
        lane: usize,
        expected: [f32; 4],
    ) {
        let actual = [
            inputs[slot].to_array()[lane],
            inputs[slot + 1].to_array()[lane],
            inputs[slot + 2].to_array()[lane],
            inputs[slot + 3].to_array()[lane],
        ];
        for (got, want) in actual.iter().zip(expected.iter()) {
            assert!(close(*got, *want), "slot {slot} lane {lane}: {got} != {want}");
        }
    }

    #[test]
    fn fetches_float_attributes_of_every_size() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);

        let mut positions = Vec::new();
        for vertex in 0..4 {
            for comp in 0..4 {
                let value = (vertex as f32) * 10.0 + comp as f32;
                positions.extend_from_slice(&value.to_le_bytes());
            }
        }
        let buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &positions);
        for (loc, size) in [(0u32, 1i32), (1, 2), (2, 3), (3, 4)] {
            ctx.vertex_attrib_pointer(loc, size, constants::FLOAT, false, 16, 0);
            ctx.enable_vertex_attrib_array(loc);
        }

        let short = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, short);
        ctx.buffer_data(constants::ARRAY_BUFFER, &5.0f32.to_le_bytes());
        ctx.vertex_attrib_pointer(4, 3, constants::FLOAT, false, 0, 0);
        ctx.enable_vertex_attrib_array(4);
        ctx.vertex_attrib_pointer(5, 2, constants::FLOAT, false, 0, 0);
        ctx.enable_vertex_attrib_array(5);

        let indices = [0u32, 1, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3];
        let inputs = fetch_attribs(&ctx, vao, &[0, 1, 2, 3], &indices, &[0u32; 16]);

        for (lane, vertex) in [0.0f32, 10.0, 20.0, 30.0].into_iter().enumerate() {
            assert_lane(&inputs, 0, lane, [vertex, 0.0, 0.0, 1.0]);
            assert_lane(&inputs, 4, lane, [vertex, vertex + 1.0, 0.0, 1.0]);
            assert_lane(&inputs, 8, lane, [vertex, vertex + 1.0, vertex + 2.0, 1.0]);
            assert_lane(
                &inputs,
                12,
                lane,
                [vertex, vertex + 1.0, vertex + 2.0, vertex + 3.0],
            );
        }

        let inputs = fetch_attribs(&ctx, vao, &[4], &[0u32; 16], &[0u32; 16]);
        assert_lane(&inputs, 16, 0, [5.0, 0.0, 0.0, 1.0]);
        let inputs = fetch_attribs(&ctx, vao, &[5], &[5u32; 16], &[0u32; 16]);
        assert_lane(&inputs, 20, 0, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn fetches_normalized_non_float_attributes() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);

        let bytes = [0u8, 128, 255, 51, 102, 204, 1, 2, 3];
        let byte_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, byte_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
        ctx.vertex_attrib_pointer(0, 3, constants::UNSIGNED_BYTE, true, 3, 0);
        ctx.enable_vertex_attrib_array(0);

        let mut shorts = Vec::new();
        for value in [-32768i16, -1, 32767, 0, 16384, -16384, 100, -100, 1] {
            shorts.extend_from_slice(&value.to_le_bytes());
        }
        let short_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, short_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &shorts);
        ctx.vertex_attrib_pointer(1, 3, constants::SHORT, true, 6, 0);
        ctx.enable_vertex_attrib_array(1);

        let indices = [0u32, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2];
        let inputs = fetch_attribs(&ctx, vao, &[0, 1], &indices, &[0u32; 16]);

        assert_lane(&inputs, 0, 0, [0.0, 128.0 / 255.0, 255.0 / 255.0, 1.0]);
        assert_lane(&inputs, 0, 1, [51.0 / 255.0, 102.0 / 255.0, 204.0 / 255.0, 1.0]);
        assert_lane(&inputs, 0, 2, [1.0 / 255.0, 2.0 / 255.0, 3.0 / 255.0, 1.0]);
        assert_lane(&inputs, 4, 0, [-1.0, -1.0 / 32767.0, 1.0, 1.0]);
        assert_lane(&inputs, 4, 1, [0.0, 16384.0 / 32767.0, -16384.0 / 32767.0, 1.0]);
        assert_lane(&inputs, 4, 2, [100.0 / 32767.0, -100.0 / 32767.0, 1.0 / 32767.0, 1.0]);
    }

    #[test]
    fn fetches_instanced_float_attributes() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);

        let mut singles = Vec::new();
        for value in [10.0f32, 20.0, 30.0, 40.0] {
            singles.extend_from_slice(&value.to_le_bytes());
        }
        let single_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, single_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &singles);
        ctx.vertex_attrib_pointer(0, 1, constants::FLOAT, false, 4, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_divisor(0, 2);

        let mut triples = Vec::new();
        for instance in 0..4 {
            for comp in 0..3 {
                let value = 100.0 * (comp as f32 + 1.0) + instance as f32;
                triples.extend_from_slice(&value.to_le_bytes());
            }
        }
        let triple_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, triple_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &triples);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 12, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, 2);

        let indices = [0u32; 16];
        let uniform = fetch_attribs(&ctx, vao, &[0, 1], &indices, &[4u32; 16]);
        for lane in 0..16 {
            assert_lane(&uniform, 0, lane, [30.0, 0.0, 0.0, 1.0]);
            assert_lane(&uniform, 4, lane, [102.0, 202.0, 302.0, 1.0]);
        }

        let mixed_instances = [0u32, 1, 2, 3, 4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0];
        let mixed = fetch_attribs(&ctx, vao, &[0, 1], &indices, &mixed_instances);
        let expected_singles = [10.0f32, 10.0, 20.0, 20.0, 30.0, 30.0, 40.0, 40.0];
        for (lane, value) in expected_singles.into_iter().enumerate() {
            assert_lane(&mixed, 0, lane, [value, 0.0, 0.0, 1.0]);
        }
        for (lane, instance) in [0.0f32, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0]
            .into_iter()
            .enumerate()
        {
            let expected = [100.0 + instance, 200.0 + instance, 300.0 + instance, 1.0];
            assert_lane(&mixed, 4, lane, expected);
        }
    }

    #[test]
    fn fetches_instanced_attributes_across_instance_batches() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);

        // Five vertices per instance, so 7 instances span three 16-lane batches.
        let mut positions = Vec::new();
        for vertex in 0..5u32 {
            positions.extend_from_slice(&(vertex as f32).to_le_bytes());
            positions.extend_from_slice(&(vertex as f32 * 2.0).to_le_bytes());
        }
        let pos_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &positions);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let mut offsets = Vec::new();
        for instance in 0..7u32 {
            offsets.extend_from_slice(&(instance as f32 * 10.0).to_le_bytes());
            offsets.extend_from_slice(&(instance as f32 * 10.0 + 1.0).to_le_bytes());
        }
        let off_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &offsets);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, 1);

        let mut ids = Vec::new();
        for element in 0..4u32 {
            for comp in 0..3 {
                ids.extend_from_slice(&(element as f32 * 100.0 + comp as f32).to_le_bytes());
            }
        }
        let id_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, id_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &ids);
        ctx.vertex_attrib_pointer(2, 3, constants::FLOAT, false, 12, 0);
        ctx.enable_vertex_attrib_array(2);
        ctx.vertex_attrib_divisor(2, 2);

        let vao_copy = ctx.vaos.get(&vao).expect("vao").clone();
        let active = [(0u32, 0u32), (1, 4), (2, 8)];
        let (per_vertex, per_instance, data_slices) =
            resolve_for_test(&ctx, &vao_copy, &active);

        let pairs: Vec<(u32, u32)> =
            (0..7u32).flat_map(|instance| (0..5u32).map(move |vertex| (vertex, instance))).collect();
        assert_eq!(pairs.len(), 35);
        assert_eq!(pairs.chunks(16).count(), 3);
        for batch in pairs.chunks(16) {
            let mut indices = [0u32; 16];
            let mut instances = [0u32; 16];
            for (lane, &(vertex, instance)) in batch.iter().enumerate() {
                indices[lane] = vertex;
                instances[lane] = instance;
            }
            let (last_vertex, last_instance) = *batch.last().expect("batch");
            for lane in batch.len()..16 {
                indices[lane] = last_vertex;
                instances[lane] = last_instance;
            }
            let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
            GlContext::fetch_attrib_inputs_instanced(
                &per_vertex,
                &per_instance,
                &data_slices,
                &indices,
                &instances,
                LaneRuns::classify(&indices),
                &mut inputs,
            );
            for lane in 0..16 {
                let vertex = indices[lane] as f32;
                let instance = instances[lane];
                let element = (instance / 2) as f32;
                assert_eq!(inputs[0].to_array()[lane].to_bits(), vertex.to_bits());
                assert_eq!(inputs[1].to_array()[lane].to_bits(), (vertex * 2.0).to_bits());
                assert_eq!(inputs[2].to_array()[lane].to_bits(), 0.0f32.to_bits());
                assert_eq!(inputs[3].to_array()[lane].to_bits(), 1.0f32.to_bits());
                assert_eq!(inputs[4].to_array()[lane].to_bits(), (instance as f32 * 10.0).to_bits());
                assert_eq!(
                    inputs[5].to_array()[lane].to_bits(),
                    (instance as f32 * 10.0 + 1.0).to_bits()
                );
                assert_eq!(inputs[6].to_array()[lane].to_bits(), 0.0f32.to_bits());
                assert_eq!(inputs[7].to_array()[lane].to_bits(), 1.0f32.to_bits());
                assert_eq!(inputs[8].to_array()[lane].to_bits(), (element * 100.0).to_bits());
                assert_eq!(inputs[9].to_array()[lane].to_bits(), (element * 100.0 + 1.0).to_bits());
                assert_eq!(
                    inputs[10].to_array()[lane].to_bits(),
                    (element * 100.0 + 2.0).to_bits()
                );
                assert_eq!(inputs[11].to_array()[lane].to_bits(), 1.0f32.to_bits());
            }
        }
    }

    #[test]
    fn draws_arrays_and_elements_in_batches() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec3 a_pos;\nvoid main(){gl_Position=vec4(a_pos,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vertex_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
        let mut vertices = Vec::new();
        for index in 0..33 {
            let x = (index % 3) as f32 - 1.0;
            let y = ((index / 3) % 3) as f32 - 1.0;
            vertices.extend_from_slice(&x.to_le_bytes());
            vertices.extend_from_slice(&y.to_le_bytes());
            vertices.extend_from_slice(&0.0f32.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 12, 0);
        ctx.enable_vertex_attrib_array(0);

        ctx.last_vertex_batches = 0;
        ctx.draw_arrays(constants::TRIANGLES, 0, 33);
        assert_eq!(ctx.last_vertex_batches, 3);

        ctx.last_vertex_batches = 0;
        ctx.draw_arrays(constants::TRIANGLES, 0, 20);
        assert_eq!(ctx.last_vertex_batches, 2);

        let byte_indices: Vec<u8> = (0..20u32).map(|i| (i % 33) as u8).collect();
        let byte_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, byte_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &byte_indices);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(constants::TRIANGLES, 20, constants::UNSIGNED_BYTE, 0);
        assert_eq!(ctx.last_vertex_batches, 2);

        let short_indices: Vec<u16> = (0..17u32).map(|i| (i % 33) as u16).collect();
        let mut short_bytes = Vec::new();
        for index in &short_indices {
            short_bytes.extend_from_slice(&index.to_le_bytes());
        }
        let short_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, short_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &short_bytes);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(constants::TRIANGLES, 17, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.last_vertex_batches, 2);

        let int_indices: Vec<u32> = (0..16u32).map(|i| i % 33).collect();
        let mut int_bytes = Vec::new();
        for index in &int_indices {
            int_bytes.extend_from_slice(&index.to_le_bytes());
        }
        let int_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, int_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &int_bytes);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(constants::TRIANGLES, 16, constants::UNSIGNED_INT, 0);
        assert_eq!(ctx.last_vertex_batches, 1);

        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn enforces_memory_budget_without_destroying_data() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            api: GlApi::WebGl1,
            depth: false,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: 4096,
        })
        .expect("context");
        let buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &[7u8; 100]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let previous = ctx.buffers.get(&buffer).expect("buffer").data.clone();

        ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 16 * 1024]);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.buffers.get(&buffer).expect("buffer").data, previous);
        assert!(ctx.memory_used_bytes() <= 4096);

        ctx.buffer_data_zeroed(constants::ARRAY_BUFFER, 16 * 1024);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.buffers.get(&buffer).expect("buffer").data, previous);
    }

    #[test]
    fn renders_offscreen_and_syncs_color_texture() {
        let mut ctx = context(GlApi::WebGl2);
        let texture = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, texture);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let framebuffer = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, framebuffer);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            texture,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );

        ctx.clear_color(0.25, 0.5, 0.75, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let pixels = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(pixels.len(), 8 * 8 * 4);
        assert_eq!(&pixels[0..4], &[64, 128, 191, 255]);

        let (width, height, data) = ctx
            .textures
            .get(&texture)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("texture readback");
        assert_eq!((width, height), (8, 8));
        assert_eq!(&data[0..4], &[64, 128, 191, 255]);

        let empty = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, empty);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
        );
    }

    #[test]
    fn uniform_mutation_between_draws_updates_output() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform vec4 u_color;\n\
             void main(){gl_FragColor=u_color;}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        let color = ctx.get_uniform_location(prog, "u_color");
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform4f(color, 1.0, 0.0, 0.0, 1.0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform4f(color, 0.0, 1.0, 0.0, 1.0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255], "uniform mutation was cached");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn switching_programs_keeps_each_programs_uniforms() {
        let mut ctx = context(GlApi::WebGl1);
        let vs = "precision highp float;\nattribute vec2 a_pos;\n\
                  void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
        let fs = "precision mediump float;\nuniform vec4 u_color;\n\
                  void main(){gl_FragColor=u_color;}";
        let red = link(&mut ctx, vs, fs);
        let green = link(&mut ctx, vs, fs);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);

        let red_color = ctx.get_uniform_location(red, "u_color");
        let green_color = ctx.get_uniform_location(green, "u_color");
        ctx.use_program(red);
        ctx.uniform4f(red_color, 1.0, 0.0, 0.0, 1.0);
        ctx.use_program(green);
        ctx.uniform4f(green_color, 0.0, 1.0, 0.0, 1.0);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.use_program(red);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.use_program(green);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255]);

        // Switching back without touching uniforms must restore the first program's value.
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.use_program(red);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255], "program uniforms were shared");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn uniform_block_updates_between_draws_are_reflected() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
        );
        let block = ctx.get_uniform_block_index(prog, "Block");
        assert_ne!(block, constants::INVALID_INDEX);

        let red = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, red);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([1.0, 0.0, 0.0, 1.0]));
        let green = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, green);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([0.0, 1.0, 0.0, 1.0]));
        let blue = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, blue);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([0.0, 0.0, 1.0, 1.0]));
        let white = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, white);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([1.0, 1.0, 1.0, 1.0]));

        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, red);
        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 1, white);
        ctx.uniform_block_binding(prog, block, 0);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        assert_eq!(ubo_sync_generation(&ctx, prog), ctx.ubo_generation);

        // `buffer_sub_data` on the bound UBO must invalidate the cached copy.
        ctx.bind_buffer(constants::UNIFORM_BUFFER, red);
        ctx.buffer_sub_data(constants::UNIFORM_BUFFER, 0, &rgba_bytes([0.0, 1.0, 0.0, 1.0]));
        assert_ne!(ubo_sync_generation(&ctx, prog), ctx.ubo_generation);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255], "UBO update was cached");
        assert_eq!(ubo_sync_generation(&ctx, prog), ctx.ubo_generation);

        // Rebinding the block's binding point to another UBO must invalidate the copy too.
        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, blue);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 255, 255], "UBO binding switch was cached");

        // Moving the program's block to a second binding point must invalidate as well.
        ctx.uniform_block_binding(prog, block, 1);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 255, 255, 255], "block binding change was cached");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn out_of_bounds_vertex_and_index_reads_do_not_panic() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);

        // A 3-byte element buffer cannot supply three u16 indices.
        let short_indices = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, short_indices);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8, 1, 2]);
        ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

        // An offset past the element buffer is rejected before any read.
        ctx.draw_elements(constants::TRIANGLES, 1, constants::UNSIGNED_BYTE, 8);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

        // A valid index into a too-short vertex buffer reads zeros, as WebGL allows.
        let long_indices = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, long_indices);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8, 1, 100]);
        ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_BYTE, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.draw_arrays(constants::TRIANGLES, 1000, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    fn covering_triangle(ctx: &mut GlContext) {
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut vertices = Vec::new();
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
    }

    fn center_pixel(ctx: &mut GlContext) -> [u8; 4] {
        let pixels = ctx.read_pixels(4, 4, 1, 1);
        [pixels[0], pixels[1], pixels[2], pixels[3]]
    }

    fn rgba_bytes(values: [f32; 4]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_le_bytes()).collect()
    }

    fn ubo_sync_generation(ctx: &GlContext, prog: u32) -> u64 {
        ctx.programs.get(&prog).expect("program").ubo_sync_generation
    }

    #[test]
    fn feeds_uniform_blocks_into_stage_uniforms() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nvoid main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\nout vec4 fragColor;\nvoid main(){fragColor=tint;}",
        );
        let block = ctx.get_uniform_block_index(prog, "Block");
        assert_ne!(block, constants::INVALID_INDEX);
        assert_eq!(ctx.get_uniform_block_index(prog, "Missing"), constants::INVALID_INDEX);

        let ubo = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        let mut data = Vec::new();
        for value in [1.0f32, 0.0, 0.0, 1.0] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 3, ubo);
        ctx.uniform_block_binding(prog, block, 3);

        ctx.use_program(prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);

        let program = ctx.programs.get(&prog).expect("program");
        let compiled = program.compiled.as_ref().expect("compiled");
        let tint = compiled
            .uniforms
            .iter()
            .find(|uniform| uniform.name == "Block.tint")
            .expect("Block.tint");
        let offset = tint.fs_offset.expect("fs offset") as usize;
        assert_eq!(&program.fs_uniforms[offset..offset + 4], &[1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn bool_uniforms_store_lane_masks() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform bool u_flag;\nuniform bvec2 u_flags;\n\
             void main(){gl_FragColor=vec4(u_flag?4.0:0.0,(!u_flag)?0.5:0.0,\
             u_flags.x?0.25:0.0,u_flags.y?0.125:0.0);}",
        );
        ctx.use_program(prog);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vertex_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
        let mut vertices = Vec::new();
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let flag = ctx.get_uniform_location(prog, "u_flag");
        let flags = ctx.get_uniform_location(prog, "u_flags");
        assert!(flag >= 0 && flags >= 0, "missing bool uniforms");

        // Each sample redraws the covering triangle with the current uniform values.
        let center = |ctx: &mut GlContext| {
            ctx.draw_arrays(constants::TRIANGLES, 0, 3);
            let pixels = ctx.read_pixels(4, 4, 1, 1);
            [pixels[0], pixels[1], pixels[2], pixels[3]]
        };

        // Integer setters: nonzero lanes become all-ones masks, not 1.0.
        ctx.uniform1i(flag, 1);
        ctx.uniform2i(flags, 0, 0);
        assert_eq!(center(&mut ctx), [255, 0, 0, 0], "u_flag=1");

        ctx.uniform1i(flag, 0);
        ctx.uniform2i(flags, 1, 0);
        assert_eq!(center(&mut ctx), [0, 128, 64, 0], "u_flag=0, u_flags.x=1");

        ctx.uniform2iv(flags, &[0, 1]);
        assert_eq!(center(&mut ctx), [0, 128, 0, 32], "u_flags.y=1");

        // Float setters take the same conversion, including an already-masked lane.
        ctx.uniform1f(flag, 1.0);
        ctx.uniform2fv(flags, &[1.0, 0.0]);
        assert_eq!(center(&mut ctx), [255, 0, 64, 0], "u_flag=1.0");

        ctx.uniform1fv(flag, &[f32::from_bits(u32::MAX)]);
        assert_eq!(center(&mut ctx), [255, 0, 64, 0], "u_flag already masked");

        ctx.uniform1fv(flag, &[0.0]);
        ctx.uniform2fv(flags, &[0.0, 0.0]);
        assert_eq!(center(&mut ctx), [0, 128, 0, 0], "u_flag=0.0");

        ctx.uniform1i(flag, 1);
        ctx.uniform2i(flags, 1, 1);
        assert_eq!(center(&mut ctx), [255, 0, 64, 32], "both u_flags lanes");

        // The stored lanes are the exact mask bits that And/Or/Select consume.
        let program = ctx.programs.get(&prog).expect("program");
        let compiled = program.compiled.as_ref().expect("compiled");
        let fs_offset = |name: &str| {
            compiled
                .uniforms
                .iter()
                .find(|uniform| uniform.name == name)
                .and_then(|uniform| uniform.fs_offset)
                .expect("fs offset") as usize
        };
        let flag_offset = fs_offset("u_flag");
        let flags_offset = fs_offset("u_flags");
        assert_eq!(program.fs_uniforms[flag_offset].to_bits(), u32::MAX);
        let flag_bits: Vec<u32> = program.fs_uniforms[flags_offset..flags_offset + 2]
            .iter()
            .map(|lane| lane.to_bits())
            .collect();
        assert_eq!(flag_bits, [u32::MAX, u32::MAX]);

        // Sampler uniforms keep the integer unit index untouched by bool conversion.
        let sampler_prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform sampler2D u_tex;\n\
             void main(){gl_FragColor=texture2D(u_tex,vec2(0.5));}",
        );
        ctx.use_program(sampler_prog);
        let sampler = ctx.get_uniform_location(sampler_prog, "u_tex");
        ctx.uniform1i(sampler, 3);
        let program = ctx.programs.get(&sampler_prog).expect("sampler program");
        let slot = program
            .compiled
            .as_ref()
            .expect("compiled")
            .uniforms
            .iter()
            .find(|uniform| uniform.name == "u_tex")
            .and_then(|uniform| uniform.fs_sampler.or(uniform.vs_sampler))
            .expect("sampler slot") as usize;
        assert_eq!(program.fs_sampler_units[slot], 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn instanced_draws_keep_vertex_uniforms_across_instances() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             uniform vec4 u_shift;\nvarying vec2 v_uv;\nvoid main(){v_uv=a_pos;\
             gl_Position=vec4(a_pos+a_off+u_shift.xy,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_uv;\nuniform vec4 u_tint;\n\
             void main(){gl_FragColor=u_tint*(0.5+0.5*v_uv.x);}",
        );
        ctx.use_program(prog);
        ctx.uniform4f(ctx.get_uniform_location(prog, "u_shift"), 0.0, 0.0, 0.0, 0.0);
        ctx.uniform4f(ctx.get_uniform_location(prog, "u_tint"), 2.0, 2.0, 2.0, 2.0);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let pos_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
        let mut pos = Vec::new();
        for value in [-0.5f32, -0.5, 0.5, -0.5, 0.0, 0.5] {
            pos.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let off_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
        let mut off = Vec::new();
        for value in [-0.5f32, -0.5, 0.5, 0.5] {
            off.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &off);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, 1);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 3, 2);

        let pixels = ctx.read_pixels(0, 0, 8, 8);
        let red_at = |x: usize, y: usize| pixels[(y * 8 + x) * 4];
        assert!(red_at(1, 1) > 100, "instance 0 missing: {}", red_at(1, 1));
        assert!(red_at(6, 6) > 100, "instance 1 missing: {}", red_at(6, 6));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn instanced_triangles_drop_incomplete_trailing_vertices() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             uniform vec4 u_shift;\nvarying vec2 v_uv;\nvoid main(){v_uv=a_pos;\
             gl_Position=vec4(a_pos+a_off+u_shift.xy,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_uv;\n\
             void main(){gl_FragColor=vec4(v_uv*0.5+0.5,0.0,1.0);}",
        );
        ctx.use_program(prog);
        let shift = ctx.get_uniform_location(prog, "u_shift");
        ctx.uniform4f(shift, 0.0, 0.0, 0.0, 0.0);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let pos_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
        // Two triangles plus a seventh vertex that must not start instance 1.
        let mut pos = Vec::new();
        for value in [
            -0.3f32, -0.5, 0.3, -0.5, 0.0, 0.5, 0.3, 0.5, -0.3, 0.5, 0.0, -0.5, 0.0, -0.95,
        ] {
            pos.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let off_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
        let mut off = Vec::new();
        for value in [-0.5f32, 0.0, 0.5, 0.0] {
            off.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &off);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, 1);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 7, 2);
        assert_eq!(ctx.last_vertex_batches, 1, "12 vertices fit one packed batch");
        let batched = ctx.read_pixels(0, 0, 8, 8);

        // Reference: the same two instances drawn one at a time, without the trailing vertex.
        ctx.clear(constants::COLOR_BUFFER_BIT);
        for shift_x in [0.0f32, 1.0] {
            ctx.uniform4f(shift, shift_x, 0.0, 0.0, 0.0);
            ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 6, 1);
        }
        let reference = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(batched, reference, "trailing vertex bled into instance 1");

        let painted = |pixels: &[u8], x0: usize, x1: usize| -> usize {
            (0..8)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|&(x, y)| pixels[(y * 8 + x) * 4] > 20 || pixels[(y * 8 + x) * 4 + 1] > 20)
                .count()
        };
        assert!(painted(&batched, 0, 4) > 0, "instance 0 painted nothing");
        assert!(painted(&batched, 4, 8) > 0, "instance 1 painted nothing");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn packs_small_instanced_draws_into_full_vertex_batches() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 16,
            height: 16,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             varying float v_id;\nvoid main(){v_id=float(gl_InstanceID);\
             gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
            "precision mediump float;\nvarying float v_id;\n\
             void main(){gl_FragColor=vec4(v_id/15.0,0.5,0.0,1.0);}",
        );
        ctx.use_program(prog);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let pos_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
        let mut pos = Vec::new();
        for value in [-0.12f32, -0.12, 0.12, -0.12, -0.12, 0.12, -0.12, 0.12, 0.12, -0.12, 0.12, 0.12]
        {
            pos.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        // A 4x4 grid of cells, one instance per cell, at 4 px per cell on a 16x16 target.
        let off_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
        let mut off = Vec::new();
        for instance in 0..16u32 {
            let x = (instance % 4) as f32 * 0.5 - 0.75;
            let y = (instance / 4) as f32 * 0.5 - 0.75;
            off.extend_from_slice(&x.to_le_bytes());
            off.extend_from_slice(&y.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &off);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, 1);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 6, 16);
        assert_eq!(ctx.last_vertex_batches, 6, "96 vertices pack into six 16-lane batches");

        let pixels = ctx.read_pixels(0, 0, 16, 16);
        for instance in 0..16u32 {
            let x = (instance % 4) as usize * 4 + 2;
            let y = (instance / 4) as usize * 4 + 2;
            let pixel = &pixels[(y * 16 + x) * 4..][..4];
            let expected_red = (instance * 17) as i32;
            assert!(
                (pixel[0] as i32 - expected_red).abs() <= 1,
                "instance {instance} red {} != {expected_red}",
                pixel[0]
            );
            assert!(pixel[1] > 100, "instance {instance} missing at ({x},{y})");
        }
        // The profiled 256 x 6 quad draw is one raster pass of 96 full vertex batches.
        ctx.last_vertex_batches = 0;
        ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 6, 256);
        assert_eq!(ctx.last_vertex_batches, 96);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn instanced_point_draw_packs_five_vertex_instances_across_batches() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 16,
            height: 16,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             void main(){gl_PointSize=2.0;gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let pos_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
        let mut pos = Vec::new();
        for (x, y) in [(-0.04f32, -0.04f32), (0.04, -0.04), (-0.04, 0.04), (0.04, 0.04), (0.0, 0.0)]
        {
            pos.extend_from_slice(&x.to_le_bytes());
            pos.extend_from_slice(&y.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let off_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
        let mut off = Vec::new();
        for instance in 0..7u32 {
            let x = -0.75 + instance as f32 * 0.25;
            off.extend_from_slice(&x.to_le_bytes());
            off.extend_from_slice(&0.0f32.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &off);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, 1);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_arrays_instanced(constants::POINTS, 0, 5, 7);
        assert_eq!(ctx.last_vertex_batches, 3, "35 vertices pack into three batches");
        let batched = ctx.read_pixels(0, 0, 16, 16);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        for instance in 0..7u32 {
            let offset = instance as usize * 8;
            ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, offset);
            ctx.draw_arrays_instanced(constants::POINTS, 0, 5, 1);
        }
        assert_eq!(ctx.last_vertex_batches, 7);
        assert_eq!(batched, ctx.read_pixels(0, 0, 16, 16), "packed instances differ");
        assert!(batched.chunks_exact(4).any(|pixel| pixel[0] > 200));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// Builds a 64x64 context with a 24-vertex, 36-index quad mesh and the offset buffer for
    /// `instances` draws at `divisor`. Returns the context and the `u_base` uniform location.
    fn dedup_instanced_mesh(instances: u32, divisor: u32) -> (GlContext, i32) {
        let mut ctx = GlContext::new(ContextConfig {
            width: 64,
            height: 64,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             uniform float u_base;\nvarying vec2 v_uv;\nvarying float v_id;\
             varying float v_vertex;\nvoid main(){v_uv=a_pos;v_id=u_base+float(gl_InstanceID);\
             v_vertex=float(gl_VertexID);gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_uv;\nvarying float v_id;\
             varying float v_vertex;\nvoid main(){gl_FragColor=\
             vec4(v_id/16.0,v_vertex/24.0,v_uv.x+0.5,1.0);}",
        );
        ctx.use_program(prog);
        let base = ctx.get_uniform_location(prog, "u_base");
        ctx.uniform1f(base, 0.0);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let pos_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
        let mut pos = Vec::new();
        for quad in 0..6u32 {
            let x = -0.45 + quad as f32 * 0.15;
            for (dx, dy) in [(0.0f32, 0.0f32), (0.12, 0.0), (0.12, 0.2), (0.0, 0.2)] {
                pos.extend_from_slice(&(x + dx).to_le_bytes());
                pos.extend_from_slice(&(dy - 0.1).to_le_bytes());
            }
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let mut index_bytes = Vec::new();
        for quad in 0..6u16 {
            let first = quad * 4;
            for index in [first, first + 1, first + 2, first, first + 2, first + 3] {
                index_bytes.extend_from_slice(&index.to_le_bytes());
            }
        }
        let index_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

        let elements = instances.div_ceil(divisor);
        let mut off = Vec::new();
        for element in 0..elements {
            let x = -0.4 + (element % 5) as f32 * 0.2;
            let y = -0.2 + (element / 5) as f32 * 0.4;
            off.extend_from_slice(&x.to_le_bytes());
            off.extend_from_slice(&y.to_le_bytes());
        }
        let off_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &off);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, divisor);
        (ctx, base)
    }

    /// Draws `instances` one at a time, rebinding `a_off` to each instance's element and
    /// passing the instance id through `u_base` since a single-instance draw reports id 0.
    fn draw_instances_separately(ctx: &mut GlContext, base: i32, instances: u32, divisor: u32) {
        for instance in 0..instances {
            let offset = (instance / divisor) as usize * 8;
            ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, offset);
            ctx.uniform1f(base, instance as f32);
            ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 1);
        }
    }

    #[test]
    fn packs_deduped_instanced_draws_without_changing_pixels() {
        for divisor in [1u32, 2] {
            let (mut ctx, base) = dedup_instanced_mesh(10, divisor);
            ctx.clear_color(0.0, 0.0, 0.0, 1.0);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.last_vertex_batches = 0;
            ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 10);
            assert_eq!(
                ctx.last_vertex_batches, 15,
                "divisor {divisor}: 240 unique vertices pack into 15 full batches"
            );
            let batched = ctx.read_pixels(0, 0, 64, 64);

            ctx.clear(constants::COLOR_BUFFER_BIT);
            draw_instances_separately(&mut ctx, base, 10, divisor);
            let reference = ctx.read_pixels(0, 0, 64, 64);

            assert_eq!(batched, reference, "divisor {divisor}: batched pixels differ");
            let lit = batched.chunks_exact(4).filter(|px| px[1] > 0 || px[2] > 0).count();
            assert!(lit > 100, "divisor {divisor}: only {lit} lit pixels");
            assert_eq!(ctx.get_error(), constants::NO_ERROR);
        }
    }

    #[test]
    fn partial_deduped_instance_batch_matches_single_instances() {
        let (mut ctx, base) = dedup_instanced_mesh(5, 1);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 5);
        assert_eq!(
            ctx.last_vertex_batches, 8,
            "120 unique vertices pack into seven full batches and 8 lanes"
        );
        let batched = ctx.read_pixels(0, 0, 64, 64);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        draw_instances_separately(&mut ctx, base, 5, 1);
        let reference = ctx.read_pixels(0, 0, 64, 64);
        assert_eq!(batched, reference, "partial final batch changed pixels");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn indexed_draws_shade_each_unique_vertex_once() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vertex_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
        let mut vertices = Vec::new();
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let mut index_bytes = Vec::new();
        for index in 0..96u16 {
            index_bytes.extend_from_slice(&(index % 3).to_le_bytes());
        }
        let index_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(constants::TRIANGLES, 96, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.last_vertex_batches, 1, "three unique vertices need one batch");
        let indexed_pixels = ctx.read_pixels(0, 0, 8, 8);
        assert!(indexed_pixels[(4 * 8 + 4) * 4] > 200);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.last_vertex_batches, 1);
        assert_eq!(indexed_pixels, ctx.read_pixels(0, 0, 8, 8));
    }

    #[test]
    fn indexed_torus_shades_unique_vertices_once() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);

        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vertex_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
        let mut vertices = Vec::new();
        for index in 0..1089u32 {
            let x = (index % 33) as f32 / 16.0 - 1.0;
            let y = (index / 33) as f32 / 16.0 - 1.0;
            vertices.extend_from_slice(&x.to_le_bytes());
            vertices.extend_from_slice(&y.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        let mut index_bytes = Vec::new();
        for index in 0..6144u32 {
            index_bytes.extend_from_slice(&((index % 1089) as u16).to_le_bytes());
        }
        let index_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

        ctx.last_vertex_batches = 0;
        ctx.draw_elements(constants::TRIANGLES, 6144, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.last_vertex_batches, 69, "1089 unique vertices in 16-lane batches");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn reuses_index_scratch_between_element_counts() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvoid main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut verts = Vec::new();
        // Upper-left triangle then lower-right triangle, split along the screen diagonal.
        for value in [
            -1.0f32, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 1.0, -1.0,
        ] {
            verts.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        let mut index_bytes = Vec::new();
        for index in 0..6u16 {
            index_bytes.extend_from_slice(&index.to_le_bytes());
        }
        let ebo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, 6, constants::UNSIGNED_SHORT, 0);
        let both = ctx.read_pixels(0, 0, 8, 8);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
        let first_only = ctx.read_pixels(0, 0, 8, 8);

        let red_at = |pixels: &[u8], x: usize, y: usize| pixels[(y * 8 + x) * 4];
        assert!(red_at(&both, 1, 1) > 200 && red_at(&both, 6, 6) > 200);
        assert!(red_at(&first_only, 1, 1) > 200, "first triangle missing");
        assert_eq!(red_at(&first_only, 6, 6), 0, "stale index drew the second triangle");

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, 6, constants::UNSIGNED_SHORT, 0);
        assert_eq!(both, ctx.read_pixels(0, 0, 8, 8), "scratch reuse changed the draw");
    }

    #[test]
    fn reuses_vertex_outputs_across_varying_counts() {
        const FEW_VS: &str = "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v0;\n\
            void main(){v0=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}";
        const FEW_FS: &str = "precision mediump float;\nvarying vec2 v0;\n\
            void main(){gl_FragColor=vec4(0.0,0.0,1.0,1.0);}";
        const MANY_VS: &str = "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v0;\
            varying vec2 v1;varying vec2 v2;varying vec2 v3;\n\
            void main(){v0=a_pos;v1=a_pos;v2=a_pos;v3=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}";
        const MANY_FS: &str = "precision mediump float;\nvarying vec2 v0;varying vec2 v1;\
            varying vec2 v2;varying vec2 v3;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}";

        let mut verts = Vec::new();
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
            verts.extend_from_slice(&value.to_le_bytes());
        }

        let mut ctx = context(GlApi::WebGl1);
        let many = link(&mut ctx, MANY_VS, MANY_FS);
        let few = link(&mut ctx, FEW_VS, FEW_FS);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        ctx.use_program(many);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.use_program(few);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let reused = ctx.read_pixels(0, 0, 8, 8);

        let mut fresh = context(GlApi::WebGl1);
        let fresh_few = link(&mut fresh, FEW_VS, FEW_FS);
        let fresh_vao = fresh.create_vertex_array();
        fresh.bind_vertex_array(fresh_vao);
        let fresh_vbo = fresh.create_buffer();
        fresh.bind_buffer(constants::ARRAY_BUFFER, fresh_vbo);
        fresh.buffer_data(constants::ARRAY_BUFFER, &verts);
        fresh.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        fresh.enable_vertex_attrib_array(0);
        fresh.use_program(fresh_few);
        fresh.clear_color(0.0, 0.0, 0.0, 1.0);
        fresh.clear(constants::COLOR_BUFFER_BIT);
        fresh.draw_arrays(constants::TRIANGLES, 0, 3);
        let expected = fresh.read_pixels(0, 0, 8, 8);

        assert_eq!(reused, expected, "stale varyings leaked between programs");
        assert_eq!(&reused[(4 * 8 + 4) * 4..][..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn capability_bits_match_enable_disable_semantics() {
        let mut ctx = context(GlApi::WebGl1);
        assert!(!ctx.is_enabled(constants::DEPTH_TEST));
        assert!(!ctx.is_enabled(constants::DITHER));
        ctx.enable(constants::DEPTH_TEST);
        ctx.enable(constants::BLEND);
        assert!(ctx.is_enabled(constants::DEPTH_TEST));
        assert!(ctx.is_enabled(constants::BLEND));
        assert!(!ctx.is_enabled(constants::CULL_FACE));
        ctx.disable(constants::DEPTH_TEST);
        assert!(!ctx.is_enabled(constants::DEPTH_TEST));
        assert!(ctx.is_enabled(constants::BLEND));

        ctx.enable(0x1234);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        ctx.disable(0x1234);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        assert!(!ctx.is_enabled(0x1234));
    }

    #[test]
    fn blits_between_default_and_framebuffers() {
        let mut ctx = context(GlApi::WebGl2);
        ctx.clear_color(0.25, 0.5, 0.75, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let expected = [64u8, 128, 191, 255];

        let make_fbo = |ctx: &mut GlContext| -> u32 {
            let texture = ctx.create_texture();
            ctx.bind_texture(constants::TEXTURE_2D, texture);
            ctx.tex_image_2d(
                constants::TEXTURE_2D,
                0,
                constants::RGBA8,
                8,
                8,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                None,
            );
            let fbo = ctx.create_framebuffer();
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
            ctx.framebuffer_texture_2d(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                constants::TEXTURE_2D,
                texture,
                0,
            );
            fbo
        };
        let fbo_a = make_fbo(&mut ctx);
        let fbo_b = make_fbo(&mut ctx);

        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, 0);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo_a);
        ctx.blit_framebuffer(0, 0, 8, 8, 0, 0, 8, 8, constants::COLOR_BUFFER_BIT, constants::NEAREST);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_a);
        assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);

        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, 0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_a);
        ctx.blit_framebuffer(0, 0, 8, 8, 0, 0, 8, 8, constants::COLOR_BUFFER_BIT, constants::NEAREST);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, 0);
        assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);

        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_a);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo_b);
        ctx.blit_framebuffer(0, 0, 8, 8, 0, 0, 8, 8, constants::COLOR_BUFFER_BIT, constants::NEAREST);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_b);
        assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
        ctx.blit_framebuffer(0, 0, 8, 8, 0, 0, 8, 8, constants::COLOR_BUFFER_BIT, constants::NEAREST);
        assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    fn uniform_gen(ctx: &GlContext, prog: u32) -> u64 {
        ctx.programs.get(&prog).expect("program").uniform_gen
    }

    #[test]
    fn uniform_generation_only_bumps_on_real_changes() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(&mut ctx, VS, FS);
        ctx.use_program(prog);
        let tint = ctx.get_uniform_location(prog, "u_tint");
        let start = uniform_gen(&ctx, prog);
        ctx.uniform4f(tint, 1.0, 0.0, 0.0, 1.0);
        let changed = uniform_gen(&ctx, prog);
        assert_ne!(changed, start);
        ctx.uniform4f(tint, 1.0, 0.0, 0.0, 1.0);
        assert_eq!(
            uniform_gen(&ctx, prog),
            changed,
            "an identical uniform write must not invalidate the draw cache"
        );
        ctx.uniform4f(tint, 0.0, 1.0, 0.0, 1.0);
        assert_ne!(uniform_gen(&ctx, prog), changed);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// The vertex kernel is recognized at link time and folded into a plan on the first draw.
    #[test]
    fn link_program_caches_the_vertex_kernel() {
        let mut ctx = context(GlApi::WebGl1);
        let affine = link(
            &mut ctx,
            "precision highp float;\nattribute vec3 a_pos;\nuniform mat4 u_mvp;\n\
             varying vec2 v_uv;\n\
             void main(){v_uv=a_pos.xy;gl_Position=u_mvp*vec4(a_pos,1.0);}",
            "precision mediump float;\nvarying vec2 v_uv;\n\
             void main(){gl_FragColor=vec4(v_uv,0.0,1.0);}",
        );
        assert!(ctx.programs.get(&affine).expect("program").vs_fast.is_some(), "no vertex kernel");
        ctx.use_program(affine);
        covering_triangle(&mut ctx);
        let mvp = ctx.get_uniform_location(affine, "u_mvp");
        ctx.uniform_matrix4fv(mvp, false, &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let key = (affine, uniform_gen(&ctx, affine), 0);
        assert_eq!(ctx.vs_plan.as_ref().map(|cache| cache.key), Some(key));

        // A uniform change re-folds the plan; an unchanged draw keeps it.
        ctx.uniform_matrix4fv(mvp, false, &[2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let next = (affine, uniform_gen(&ctx, affine), 0);
        assert_ne!(next, key);
        assert_eq!(ctx.vs_plan.as_ref().map(|cache| cache.key), Some(next));
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.vs_plan.as_ref().map(|cache| cache.key), Some(next));

        // Negative control: a `sin` stage has no kernel, so no plan is ever cached for it.
        let bent = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos.x,sin(a_pos.y),0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        assert!(ctx.programs.get(&bent).expect("program").vs_fast.is_none());
        ctx.use_program(bent);
        covering_triangle(&mut ctx);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert!(ctx.vs_plan.is_none(), "a stage with no kernel cached a plan");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// ABBA throughput of the folded plan against the VM on the release torus scene.
    #[test]
    #[ignore = "timing harness: run with --release --ignored --nocapture"]
    fn vertex_kernel_scene_throughput() {
        use std::time::Instant;

        const VS: &str = r#"precision highp float;
            attribute vec3 a_pos;
            attribute vec3 a_normal;
            uniform mat4 u_mvp;
            uniform mat3 u_normal_mat;
            varying vec3 v_world;
            varying vec3 v_normal;
            void main() {
                v_world = a_pos;
                v_normal = u_normal_mat * a_normal;
                gl_Position = u_mvp * vec4(a_pos, 1.0);
            }"#;
        const FS: &str = r#"precision mediump float;
            varying vec3 v_world;
            varying vec3 v_normal;
            uniform vec3 u_base;
            void main() {
                vec3 n = normalize(v_normal);
                float d = max(dot(n, normalize(vec3(0.0, 0.0, 4.5) - v_world)), 0.0);
                gl_FragColor = vec4(u_base * (0.12 + d), 1.0);
            }"#;
        let mut ctx = GlContext::new(ContextConfig {
            width: 96,
            height: 96,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let prog = link(&mut ctx, VS, FS);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let (major, minor) = (64u32, 64u32);
        // Six vertices per quad keeps the draw non-indexed, so the timing isolates the
        // vertex stage rather than the index path.
        let mut vertices = Vec::new();
        let push = |vertices: &mut Vec<u8>, i: u32, j: u32| {
            let u = i as f32 / major as f32 * std::f32::consts::TAU;
            let (sin_u, cos_u) = u.sin_cos();
            let v = j as f32 / minor as f32 * std::f32::consts::TAU;
            let (sin_v, cos_v) = v.sin_cos();
            let ring = 1.0 + 0.42 * cos_v;
            for value in [ring * cos_u, ring * sin_u, 0.42 * sin_v] {
                vertices.extend_from_slice(&value.to_le_bytes());
            }
            for value in [cos_v * cos_u, cos_v * sin_u, sin_v] {
                vertices.extend_from_slice(&value.to_le_bytes());
            }
        };
        for i in 0..major {
            for j in 0..minor {
                let (next_i, next_j) = ((i + 1) % major, (j + 1) % minor);
                for (a, b) in [(i, j), (next_i, j), (i, next_j)] {
                    push(&mut vertices, a, b);
                }
                for (a, b) in [(next_i, j), (next_i, next_j), (i, next_j)] {
                    push(&mut vertices, a, b);
                }
            }
        }
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
        ctx.enable_vertex_attrib_array(1);
        ctx.uniform_matrix4fv(
            ctx.get_uniform_location(prog, "u_mvp"),
            false,
            &[0.9, 0.1, 0.0, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        );
        ctx.uniform_matrix3fv(
            ctx.get_uniform_location(prog, "u_normal_mat"),
            false,
            &[0.9, 0.1, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 1.0],
        );
        ctx.uniform3f(ctx.get_uniform_location(prog, "u_base"), 0.35, 0.45, 0.85);
        ctx.enable(constants::DEPTH_TEST);
        ctx.clear_color(0.04, 0.05, 0.08, 1.0);
        let count = (vertices.len() / 24) as i32;
        // A per-frame uniform write invalidates the static clip cache, so every frame really
        // shades the vertices and re-folds the plan, as an animated scene does.
        let base = ctx.get_uniform_location(prog, "u_base");
        let frame = move |ctx: &mut GlContext, tint: f32| {
            ctx.uniform3f(base, 0.35 * tint, 0.45, 0.85);
            ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
            ctx.draw_arrays(constants::TRIANGLES, 0, count);
        };
        // The fastest frame, so a busy host does not report its own contention as a result.
        let time = |ctx: &mut GlContext| {
            for index in 0..3 {
                frame(ctx, 1.0 + index as f32 * 0.01);
            }
            let mut best = f64::INFINITY;
            for index in 0..16 {
                let start = Instant::now();
                frame(ctx, 1.0 + index as f32 * 0.01);
                best = best.min(start.elapsed().as_secs_f64() * 1e3);
            }
            best
        };
        let kernel = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
        assert!(kernel.is_some(), "torus stage must match the kernel");
        let mut on = Vec::new();
        let mut off = Vec::new();
        for round in 0..2 {
            // A B B A: the outer rounds cancel any drift between the two arms.
            let arms = if round == 0 { [true, false, false, true] } else { [false, true, true, false] };
            for arm in arms {
                if let Some(program) = ctx.programs.get_mut(&prog) {
                    program.vs_fast = if arm { kernel.clone() } else { None };
                }
                ctx.vs_plan = None;
                let ms = time(&mut ctx);
                assert_eq!(ctx.vs_plan.is_some(), arm, "the plan was not the arm under test");
                if arm { on.push(ms) } else { off.push(ms) };
            }
        }
        let best = |values: &[f64]| values.iter().copied().fold(f64::INFINITY, f64::min);
        let (on, off) = (best(&on), best(&off));
        let (width, height) = ctx.dimensions();
        // A no-op draw would make the comparison meaningless, so prove the scene covers pixels.
        let covered = ctx
            .read_pixels(0, 0, width as i32, height as i32)
            .chunks_exact(4)
            .filter(|pixel| pixel[0] != 10 && pixel[1] != 12)
            .count();
        assert!(covered > 100, "the timed draw covered {covered} pixels, err {}", ctx.get_error());
        assert!(on > 0.0 && off > 0.0, "timed draw was empty: {on} {off}");
        println!(
            "torus {major}x{minor}, {count} verts, {width}x{height}, {covered} covered: kernel \
             {on:.3} ms/frame vs vm {off:.3} ms/frame = {:.2}x",
            off / on
        );
    }

    /// 24-vertex, 36-index unit box: four corners per face so every face keeps its normal.
    fn box_geometry() -> (Vec<f32>, Vec<u16>) {
        const CORNERS: [[f32; 3]; 8] = [
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ];
        // Per face: its four corner indices in counter-clockwise order, and its normal.
        const FACES: [([usize; 4], [f32; 3]); 6] = [
            ([4, 5, 6, 7], [0.0, 0.0, 1.0]),
            ([1, 0, 3, 2], [0.0, 0.0, -1.0]),
            ([5, 1, 2, 6], [1.0, 0.0, 0.0]),
            ([0, 4, 7, 3], [-1.0, 0.0, 0.0]),
            ([7, 6, 2, 3], [0.0, 1.0, 0.0]),
            ([0, 1, 5, 4], [0.0, -1.0, 0.0]),
        ];
        let mut vertices = Vec::with_capacity(24 * 6);
        let mut indices = Vec::with_capacity(36);
        for (face, (corners, normal)) in FACES.iter().enumerate() {
            let base = (face * 4) as u16;
            for corner in corners {
                vertices.extend_from_slice(&CORNERS[*corner]);
                vertices.extend_from_slice(normal);
            }
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        (vertices, indices)
    }

    /// Packs `f32` values as little-endian bytes for `bufferData`.
    fn as_bytes(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_le_bytes()).collect()
    }

    const INSTANCED_BOX_VS: &str = r#"precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute mat4 a_instance;
        uniform mat4 u_proj;
        varying vec3 v_normal;
        void main() {
            gl_Position = u_proj * a_instance * vec4(a_pos, 1.0);
            v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
        }"#;

    const INSTANCED_BOX_FS: &str = r#"precision mediump float;
        varying vec3 v_normal;
        void main() { gl_FragColor = vec4(normalize(v_normal) * 0.5 + 0.5, 1.0); }"#;

    /// Binds the box, its indices and `instances`' matrices at `divisor`, and returns the program.
    fn instanced_box_program(
        ctx: &mut GlContext,
        instances: &[[f32; 16]],
        divisor: u32,
    ) -> u32 {
        let prog = link(ctx, INSTANCED_BOX_VS, INSTANCED_BOX_FS);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let (vertices, indices) = box_geometry();
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&vertices));
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
        ctx.enable_vertex_attrib_array(1);
        let ibo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
        let mut index_bytes = Vec::new();
        for index in &indices {
            index_bytes.extend_from_slice(&index.to_le_bytes());
        }
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
        let flat: Vec<f32> = instances.iter().flat_map(|matrix| matrix.iter().copied()).collect();
        let instance_vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, instance_vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&flat));
        for column in 0..4u32 {
            let loc = 2 + column;
            ctx.vertex_attrib_pointer(loc, 4, constants::FLOAT, false, 64, column as usize * 16);
            ctx.enable_vertex_attrib_array(loc);
            ctx.vertex_attrib_divisor(loc, divisor);
        }
        ctx.uniform_matrix4fv(
            ctx.get_uniform_location(prog, "u_proj"),
            false,
            &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        );
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        prog
    }

    /// A `scale`-sized box translated to `(x, y)`, in column-major order.
    fn box_instance(x: f32, y: f32, scale: f32) -> [f32; 16] {
        [scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, x, y, 0.0, 1.0]
    }

    /// Renders `instances` boxes from `base_instance` and returns the pixels, with the vertex
    /// kernel enabled or disabled. The caller asserts which arm actually ran.
    fn render_instanced_boxes(
        ctx: &mut GlContext,
        prog: u32,
        base_instance: u32,
        instances: u32,
        kernel: bool,
    ) -> Vec<u8> {
        let saved = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
        if kernel {
            ctx.programs.get_mut(&prog).expect("program").vs_fast = saved.clone();
        }
        ctx.vs_plan = None;
        let (_, indices) = box_geometry();
        let indices: Vec<u32> = indices.iter().map(|&index| u32::from(index)).collect();
        ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
        ctx.draw_indices(
            PrimitiveMode::Triangles,
            &indices,
            base_instance,
            instances,
            false,
            None,
        );
        // Put the kernel back so the next arm starts from the same program.
        ctx.programs.get_mut(&prog).expect("program").vs_fast = saved;
        let (width, height) = ctx.dimensions();
        ctx.read_pixels(0, 0, width as i32, height as i32)
    }

    /// The instanced kernel rasterizes exactly the pixels the `ShaderVm` produces.
    #[test]
    fn instanced_kernel_matches_the_vm_pixels() {
        let mut ctx = context(GlApi::WebGl1);
        let instances = [
            box_instance(-0.55, -0.55, 0.5),
            box_instance(0.55, -0.55, 0.45),
            box_instance(-0.55, 0.55, 0.4),
            box_instance(0.55, 0.55, 0.6),
        ];
        let prog = instanced_box_program(&mut ctx, &instances, 1);
        let want = render_instanced_boxes(&mut ctx, prog, 0, instances.len() as u32, false);
        assert!(ctx.vs_plan.is_none(), "the VM arm must not build a plan");
        let got = render_instanced_boxes(&mut ctx, prog, 0, instances.len() as u32, true);
        assert!(ctx.vs_plan.is_some(), "the kernel arm must build a plan");
        let lit = want.chunks_exact(4).filter(|pixel| pixel[0] != 0).count();
        assert!(lit > 20, "the draw covered {lit} pixels, err {}", ctx.get_error());
        assert_eq!(got, want, "the instanced kernel changed a pixel");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn instanced_chunked_draw_binds_each_instance() {
        // Negative control: a draw that starts at `base_instance = 2` must bind instance 2,
        // not instance 0, so chunking an instanced draw across groups keeps its matrices.
        let mut ctx = context(GlApi::WebGl1);
        let instances = [
            box_instance(-0.7, 0.0, 0.2),
            box_instance(-0.2, 0.0, 0.3),
            box_instance(0.3, 0.0, 0.45),
            box_instance(0.7, 0.0, 0.25),
        ];
        let prog = instanced_box_program(&mut ctx, &instances, 1);
        let want = render_instanced_boxes(&mut ctx, prog, 2, 2, false);
        let got = render_instanced_boxes(&mut ctx, prog, 2, 2, true);
        assert!(ctx.vs_plan.is_some(), "the kernel arm must build a plan");
        let lit = want.chunks_exact(4).filter(|pixel| pixel[0] != 0).count();
        assert!(lit > 8, "the draw covered {lit} pixels, err {}", ctx.get_error());
        assert_eq!(got, want, "a chunked instanced draw changed a pixel");
        // Instances 0 and 1 sit at different places, so ignoring the base instance shows up.
        let all = render_instanced_boxes(&mut ctx, prog, 0, 4, true);
        assert_ne!(all, got, "the base instance was ignored");
    }

    #[test]
    fn shared_instance_matrix_at_divisor_two_matches_the_vm() {
        // Negative control: `divisor = 2` gives two instances the same matrix, so both halves
        // must read element `instance / 2` exactly as the VM does.
        let mut ctx = context(GlApi::WebGl1);
        let instances = [box_instance(-0.45, 0.0, 0.45), box_instance(0.45, 0.0, 0.45)];
        let prog = instanced_box_program(&mut ctx, &instances, 2);
        let want = render_instanced_boxes(&mut ctx, prog, 0, 4, false);
        let got = render_instanced_boxes(&mut ctx, prog, 0, 4, true);
        assert!(ctx.vs_plan.is_some(), "the kernel arm must build a plan");
        let lit = want.chunks_exact(4).filter(|pixel| pixel[0] != 0).count();
        assert!(lit > 20, "the draw covered {lit} pixels, err {}", ctx.get_error());
        assert_eq!(got, want, "a shared instance matrix changed a pixel");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn per_vertex_instance_matrix_stays_on_the_vm() {
        // Negative control: with `divisor = 0` the matrix differs per vertex, so the stage
        // expands past the plan's term cap and the draw stays on the VM.
        let mut ctx = context(GlApi::WebGl1);
        let instances = [box_instance(-0.5, 0.0, 0.3), box_instance(0.5, 0.0, 0.3)];
        let prog = instanced_box_program(&mut ctx, &instances, 0);
        assert!(ctx.programs.get(&prog).expect("program").vs_fast.is_some(), "no kernel");
        render_instanced_boxes(&mut ctx, prog, 0, 2, true);
        assert!(ctx.vs_plan.is_none(), "a per-vertex matrix must not bind per instance");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// ABBA throughput of the vertex kernel on `three_inst`: 10,000 instanced boxes.
    #[test]
    #[ignore = "timing harness: run with --release --ignored --nocapture"]
    fn instanced_cubes_vertex_throughput() {
        use std::time::Instant;

        const VS: &str = r#"precision highp float;
            attribute vec3 a_pos;
            attribute vec3 a_normal;
            attribute mat4 a_instance;
            uniform mat4 u_proj;
            uniform mat4 u_view;
            varying vec3 v_normal;
            void main() {
                gl_Position = u_proj * u_view * a_instance * vec4(a_pos, 1.0);
                v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
            }"#;
        const FS: &str = r#"precision mediump float;
            varying vec3 v_normal;
            uniform vec3 u_base;
            void main() {
                vec3 n = normalize(v_normal);
                float d = max(dot(n, normalize(vec3(0.3, 0.55, 1.0))), 0.0);
                gl_FragColor = vec4(u_base * (0.12 + 0.88 * d), 1.0);
            }"#;
        const INSTANCES: u32 = 10_000;
        const GRID: u32 = 100;

        let mut ctx = GlContext::new(ContextConfig {
            width: 48,
            height: 48,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let prog = link(&mut ctx, VS, FS);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let (vertices, indices) = box_geometry();
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&vertices));
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
        ctx.enable_vertex_attrib_array(1);
        let ibo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
        let mut index_bytes = Vec::new();
        for index in &indices {
            index_bytes.extend_from_slice(&index.to_le_bytes());
        }
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
        // One small cube per grid cell, so the frame keeps every instance on screen.
        let mut matrices = Vec::with_capacity(INSTANCES as usize * 16);
        for index in 0..INSTANCES {
            let (cell_x, cell_y) = ((index % GRID) as f32, (index / GRID) as f32);
            let scale = 0.6 / GRID as f32;
            let (tx, ty) = (cell_x / GRID as f32 * 2.0 - 1.0, cell_y / GRID as f32 * 2.0 - 1.0);
            matrices.extend_from_slice(&[
                scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, tx, ty, 0.0, 1.0,
            ]);
        }
        let instance_vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, instance_vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&matrices));
        for column in 0..4u32 {
            let loc = 2 + column;
            ctx.vertex_attrib_pointer(loc, 4, constants::FLOAT, false, 64, column as usize * 16);
            ctx.enable_vertex_attrib_array(loc);
            ctx.vertex_attrib_divisor(loc, 1);
        }
        ctx.uniform_matrix4fv(
            ctx.get_uniform_location(prog, "u_proj"),
            false,
            &[1.6, 0.0, 0.0, 0.0, 0.0, 1.6, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        );
        ctx.uniform_matrix4fv(
            ctx.get_uniform_location(prog, "u_view"),
            false,
            &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        );
        let base = ctx.get_uniform_location(prog, "u_base");
        ctx.uniform3f(base, 0.35, 0.45, 0.85);
        ctx.enable(constants::DEPTH_TEST);
        ctx.clear_color(0.04, 0.05, 0.08, 1.0);
        // A per-frame uniform write invalidates the folded plan, as an animated scene does.
        let frame = move |ctx: &mut GlContext, tint: f32| {
            ctx.uniform3f(base, 0.35 * tint, 0.45, 0.85);
            ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
            ctx.draw_elements_instanced(
                constants::TRIANGLES,
                indices.len() as i32,
                constants::UNSIGNED_SHORT,
                0,
                INSTANCES as i32,
            );
        };
        // The fastest frame, so a busy host does not report its own contention as a result.
        let time = |ctx: &mut GlContext| {
            for index in 0..3 {
                frame(ctx, 1.0 + index as f32 * 0.01);
            }
            let mut best = f64::INFINITY;
            for index in 0..16 {
                let start = Instant::now();
                frame(ctx, 1.0 + index as f32 * 0.01);
                best = best.min(start.elapsed().as_secs_f64() * 1e3);
            }
            best
        };
        let kernel = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
        assert!(kernel.is_some(), "the instanced box stage must match the kernel");
        let mut on = Vec::new();
        let mut off = Vec::new();
        for round in 0..2 {
            // A B B A: the outer rounds cancel any drift between the two arms.
            let arms =
                if round == 0 { [true, false, false, true] } else { [false, true, true, false] };
            for arm in arms {
                if let Some(program) = ctx.programs.get_mut(&prog) {
                    program.vs_fast = if arm { kernel.clone() } else { None };
                }
                ctx.vs_plan = None;
                let ms = time(&mut ctx);
                assert_eq!(ctx.vs_plan.is_some(), arm, "the plan was not the arm under test");
                if arm { on.push(ms) } else { off.push(ms) };
            }
        }
        let best = |values: &[f64]| values.iter().copied().fold(f64::INFINITY, f64::min);
        let (on, off) = (best(&on), best(&off));
        let (width, height) = ctx.dimensions();
        let covered = ctx
            .read_pixels(0, 0, width as i32, height as i32)
            .chunks_exact(4)
            .filter(|pixel| pixel[0] != 10 || pixel[1] != 12)
            .count();
        assert!(covered > 100, "the timed draw covered {covered} pixels, err {}", ctx.get_error());
        assert!(on > 0.0 && off > 0.0, "timed draw was empty: {on} {off}");
        println!(
            "three_inst {INSTANCES} boxes x {} verts, {width}x{height}, {covered} covered, \
             {} batches: kernel {on:.3} ms/frame vs vm {off:.3} ms/frame = {:.2}x",
            vertices.len() / 6,
            ctx.last_vertex_batches,
            off / on
        );
    }

    /// ABBA throughput of the vertex kernel on `lit_sphere_3d`: a 2,304-triangle lit mesh.
    #[test]
    #[ignore = "timing harness: run with --release --ignored --nocapture"]
    fn lit_mesh_vertex_throughput() {
        use std::time::Instant;

        const VS: &str = r#"precision highp float;
            attribute vec3 a_pos;
            attribute vec3 a_normal;
            uniform mat4 u_mvp;
            uniform mat3 u_model;
            varying vec3 v_normal;
            void main() {
                gl_Position = u_mvp * vec4(a_pos, 1.0);
                v_normal = normalize(u_model * a_normal);
            }"#;
        const FS: &str = r#"precision mediump float;
            varying vec3 v_normal;
            uniform vec3 u_base;
            void main() {
                float d = max(dot(normalize(v_normal), normalize(vec3(0.3, 0.55, 1.0))), 0.0);
                gl_FragColor = vec4(u_base * (0.12 + 0.88 * d), 1.0);
            }"#;
        const SEGMENTS: u32 = 24;
        const RINGS: u32 = 48;

        let mut ctx = GlContext::new(ContextConfig {
            width: 96,
            height: 96,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let prog = link(&mut ctx, VS, FS);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        // A UV sphere: (SEGMENTS + 1) x (RINGS + 1) vertices and SEGMENTS x RINGS x 2 tris.
        let mut vertices = Vec::new();
        let mut indices: Vec<u16> = Vec::new();
        for ring in 0..=RINGS {
            let v = ring as f32 / RINGS as f32 * core::f32::consts::PI;
            let (sin_v, cos_v) = v.sin_cos();
            for segment in 0..=SEGMENTS {
                let u = segment as f32 / SEGMENTS as f32 * core::f32::consts::TAU;
                let (sin_u, cos_u) = u.sin_cos();
                vertices.extend_from_slice(&[sin_v * cos_u, cos_v, sin_v * sin_u]);
                vertices.extend_from_slice(&[sin_v * cos_u, cos_v, sin_v * sin_u]);
            }
        }
        for ring in 0..RINGS {
            for segment in 0..SEGMENTS {
                let at = (ring * (SEGMENTS + 1) + segment) as u16;
                let next = at + (SEGMENTS + 1) as u16;
                indices.extend_from_slice(&[at, next, at + 1, at + 1, next, next + 1]);
            }
        }
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&vertices));
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
        ctx.enable_vertex_attrib_array(1);
        let ibo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
        let mut index_bytes = Vec::new();
        for index in &indices {
            index_bytes.extend_from_slice(&index.to_le_bytes());
        }
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
        ctx.uniform_matrix4fv(
            ctx.get_uniform_location(prog, "u_mvp"),
            false,
            &[0.9, 0.1, 0.0, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        );
        ctx.uniform_matrix3fv(
            ctx.get_uniform_location(prog, "u_model"),
            false,
            &[0.9, 0.1, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 1.0],
        );
        let base = ctx.get_uniform_location(prog, "u_base");
        ctx.uniform3f(base, 0.35, 0.45, 0.85);
        ctx.enable(constants::DEPTH_TEST);
        ctx.clear_color(0.04, 0.05, 0.08, 1.0);
        let count = indices.len() as i32;
        let frame = move |ctx: &mut GlContext, tint: f32| {
            ctx.uniform3f(base, 0.35 * tint, 0.45, 0.85);
            ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
            ctx.draw_elements(constants::TRIANGLES, count, constants::UNSIGNED_SHORT, 0);
        };
        // The fastest frame, so a busy host does not report its own contention as a result.
        let time = |ctx: &mut GlContext| {
            for index in 0..3 {
                frame(ctx, 1.0 + index as f32 * 0.01);
            }
            let mut best = f64::INFINITY;
            for index in 0..16 {
                let start = Instant::now();
                frame(ctx, 1.0 + index as f32 * 0.01);
                best = best.min(start.elapsed().as_secs_f64() * 1e3);
            }
            best
        };
        let kernel = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
        assert!(kernel.is_some(), "the lit sphere stage must match the kernel");
        let op_count = kernel.as_ref().map_or(0, VsFastKernel::op_count);
        let mut on = Vec::new();
        let mut off = Vec::new();
        for round in 0..2 {
            let arms =
                if round == 0 { [true, false, false, true] } else { [false, true, true, false] };
            for arm in arms {
                if let Some(program) = ctx.programs.get_mut(&prog) {
                    program.vs_fast = if arm { kernel.clone() } else { None };
                }
                ctx.vs_plan = None;
                let ms = time(&mut ctx);
                assert_eq!(ctx.vs_plan.is_some(), arm, "the plan was not the arm under test");
                if arm { on.push(ms) } else { off.push(ms) };
            }
        }
        let best = |values: &[f64]| values.iter().copied().fold(f64::INFINITY, f64::min);
        let (on, off) = (best(&on), best(&off));
        let (width, height) = ctx.dimensions();
        let covered = ctx
            .read_pixels(0, 0, width as i32, height as i32)
            .chunks_exact(4)
            .filter(|pixel| pixel[0] != 10 || pixel[1] != 12)
            .count();
        assert!(covered > 100, "the timed draw covered {covered} pixels, err {}", ctx.get_error());
        assert!(on > 0.0 && off > 0.0, "timed draw was empty: {on} {off}");
        println!(
            "lit_sphere_3d {SEGMENTS}x{RINGS}, {} tris, {width}x{height}, {covered} covered, \
             {} batches ({} ops): kernel {on:.3} ms/frame vs vm {off:.3} ms/frame = {:.2}x",
            indices.len() / 3,
            ctx.last_vertex_batches,
            op_count,
            off / on
        );
    }

    /// The folded plan rasterizes exactly the pixels the `ShaderVm` produces.
    #[test]
    fn vertex_kernel_matches_the_vm_pixels() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec3 a_pos;\nattribute vec3 a_normal;\n\
             uniform mat4 u_proj;\nuniform mat4 u_model;\nuniform mat3 u_normal_mat;\n\
             varying vec3 v_normal;\n\
             void main(){v_normal=normalize(u_normal_mat*a_normal);\
             gl_Position=u_proj*(u_model*vec4(a_pos,1.0));}",
            "precision mediump float;\nvarying vec3 v_normal;\n\
             void main(){gl_FragColor=vec4(normalize(v_normal)*0.5+0.5,1.0);}",
        );
        assert!(ctx.programs.get(&prog).expect("program").vs_fast.is_some(), "no vertex kernel");
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut vertices = Vec::new();
        for value in [
            -0.9f32, -0.9, 0.0, 0.0, 0.0, 1.0, 0.9, -0.9, 0.0, 0.0, 1.0, 0.0, 0.0, 0.9, 0.0, 1.0,
            0.0, 0.0,
        ] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
        ctx.enable_vertex_attrib_array(1);
        ctx.uniform_matrix4fv(
            ctx.get_uniform_location(prog, "u_proj"),
            false,
            &[1.2, 0.0, 0.0, 0.0, 0.0, 1.2, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.1, -0.2, 0.0, 1.0],
        );
        ctx.uniform_matrix4fv(
            ctx.get_uniform_location(prog, "u_model"),
            false,
            &[0.9, 0.1, 0.0, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.05, 0.1, 0.0, 1.0],
        );
        ctx.uniform_matrix3fv(
            ctx.get_uniform_location(prog, "u_normal_mat"),
            false,
            &[0.9, 0.1, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 1.0],
        );
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let kernel = ctx.read_pixels(0, 0, 8, 8);
        // Drop the kernel and re-draw: the VM must produce the identical frame.
        if let Some(program) = ctx.programs.get_mut(&prog) {
            program.vs_fast = None;
        }
        ctx.vs_plan = None;
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let vm = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(kernel, vm, "the folded plan and the VM disagree");
        assert!(kernel.chunks_exact(4).any(|pixel| pixel[0] != 0 || pixel[1] != 0));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn repeated_draws_reuse_vertex_setup_until_a_uniform_changes() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform vec4 u_color;\n\
             void main(){gl_FragColor=u_color;}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        let color = ctx.get_uniform_location(prog, "u_color");
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.uniform4f(color, 1.0, 0.0, 0.0, 1.0);
        assert!(ctx.programs.get(&prog).expect("program").vs_setup_stable);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        let gen = uniform_gen(&ctx, prog);
        assert_eq!(ctx.last_vs_draw, (prog, gen));

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        assert_eq!(ctx.last_vs_draw, (prog, gen), "an unchanged program re-ran init_draw");

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform4f(color, 0.0, 1.0, 0.0, 1.0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255], "uniform change reused stale setup");
        assert_ne!(uniform_gen(&ctx, prog), gen);
        assert_eq!(ctx.last_vs_draw, (prog, uniform_gen(&ctx, prog)));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn relinking_the_same_program_invalidates_the_draw_cache() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        let gen = uniform_gen(&ctx, prog);
        assert!(ctx.programs.get(&prog).expect("program").vs_setup_stable);

        // Re-linking the same id with a shifted triangle must not keep the old setup regs.
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(
            vs,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos+vec2(10.0),0.0,1.0);}",
        );
        assert!(ctx.compile_shader(vs));
        ctx.attach_shader(prog, vs);
        assert!(ctx.link_program(prog));
        assert_ne!(uniform_gen(&ctx, prog), gen, "relink must invalidate the cached setup");
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255], "stale setup from the previous link");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn contiguous_float_fetch_handles_aligned_layouts_and_short_buffers() {
        let floats: Vec<f32> = (0..12).map(|i| i as f32 + 0.5).collect();
        let data: Vec<u8> = floats.iter().flat_map(|value| value.to_le_bytes()).collect();
        let attrib = ResolvedAttrib {
            slot: 0,
            enabled: true,
            generic: [0.0; 4],
            data_index: 0,
            size: 3,
            comp_size: 4,
            stride: 12,
            offset: 0,
            ty: constants::FLOAT,
            normalized: false,
            divisor: 0,
            is_float: true,
        };
        let mut bases = [0usize; 16];
        for (lane, base) in bases.iter_mut().enumerate().take(4) {
            *base = lane * 12;
        }
        let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        assert!(write_float_lanes_contiguous(&attrib, &data, &bases, &mut inputs));
        for lane in 0..4 {
            let base = lane as f32 * 3.0;
            assert_lane(&inputs, 0, lane, [base + 0.5, base + 1.5, base + 2.5, 1.0]);
        }

        // An unaligned offset must fall back to the byte-wise reader.
        let unaligned = ResolvedAttrib { offset: 2, ..attrib };
        assert!(!write_float_lanes_contiguous(&unaligned, &data, &bases, &mut inputs));

        // A lane past the buffer end falls back, and the slow path still zero-fills it.
        let short = 1.0f32.to_le_bytes();
        let short_attrib = ResolvedAttrib { size: 2, stride: 0, ..attrib };
        let mut short_inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        assert!(!write_float_lanes_contiguous(
            &short_attrib,
            &short,
            &[0; 16],
            &mut short_inputs
        ));
        write_float_lanes(&short_attrib, &short, &[0; 16], &mut short_inputs);
        assert_lane(&short_inputs, 0, 0, [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn contiguous_float_fast_paths_match_slow_bit_for_bit() {
        let floats: Vec<f32> = (0..256).map(|i| i as f32 * 0.5 - 3.0).collect();
        let data: Vec<u8> = floats.iter().flat_map(|value| value.to_le_bytes()).collect();
        let stride = 32usize;
        let offset = 4usize;
        let mut sequential = [0usize; 16];
        for (lane, base) in sequential.iter_mut().enumerate() {
            *base = offset + lane * stride;
        }
        let uniform = [offset + 3 * stride; 16];
        let mut shuffled = [0usize; 16];
        for (lane, base) in shuffled.iter_mut().enumerate() {
            *base = offset + ((lane * 7) % 16) * stride;
        }
        let mut unaligned = sequential;
        unaligned[3] = offset + 2;
        let mut out_of_bounds = sequential;
        out_of_bounds[5] = 4096;

        for size in 1..=4usize {
            let attrib = ResolvedAttrib {
                slot: 1,
                enabled: true,
                generic: [0.0; 4],
                data_index: 0,
                size,
                comp_size: 4,
                stride,
                offset,
                ty: constants::FLOAT,
                normalized: false,
                divisor: 0,
                is_float: true,
            };
            for (bases, expected_fast) in [
                (&uniform, true),
                (&sequential, true),
                (&shuffled, true),
                (&unaligned, false),
                (&out_of_bounds, false),
            ] {
                let mut fast = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                let mut slow = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                let fast_ok = write_float_lanes_contiguous(&attrib, &data, bases, &mut fast);
                assert_eq!(fast_ok, expected_fast, "size={size} bases={bases:?}");
                if fast_ok {
                    write_float_lanes_slow(&attrib, &data, bases, &mut slow);
                    for lane in 0..16 {
                        let fast_lane = fast[1].to_array()[lane];
                        let slow_lane = slow[1].to_array()[lane];
                        assert_eq!(
                            fast_lane.to_bits(),
                            slow_lane.to_bits(),
                            "size={size} lane={lane} bases={bases:?}"
                        );
                        for component in 1..4usize {
                            let fast_lane = fast[1 + component].to_array()[lane];
                            let slow_lane = slow[1 + component].to_array()[lane];
                            assert_eq!(
                                fast_lane.to_bits(),
                                slow_lane.to_bits(),
                                "size={size} component={component} lane={lane} bases={bases:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sequential_float_fetch_matches_slow_bit_for_bit() {
        let floats: Vec<f32> = (0..512).map(|i| i as f32 * 0.25 - 2.0).collect();
        let data: Vec<u8> = floats.iter().flat_map(|value| value.to_le_bytes()).collect();
        for size in 1..=4usize {
            for stride in [8usize, 12, 24, 28, 32, 36] {
                let offset = 4usize;
                let attrib = ResolvedAttrib {
                    slot: 2,
                    enabled: true,
                    generic: [0.0; 4],
                    data_index: 0,
                    size,
                    comp_size: 4,
                    stride,
                    offset,
                    ty: constants::FLOAT,
                    normalized: false,
                    divisor: 0,
                    is_float: true,
                };
                for first_index in [0u32, 3] {
                    let mut fast = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                    let mut slow = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                    let mut bases = [0usize; 16];
                    for (lane, base) in bases.iter_mut().enumerate() {
                        *base = (first_index as usize + lane)
                            .saturating_mul(stride)
                            .saturating_add(offset);
                    }
                    write_float_lanes_slow(&attrib, &data, &bases, &mut slow);
                    let ok = write_float_lanes_sequential(
                        &attrib,
                        &data,
                        first_index,
                        &mut fast,
                    );
                    let in_range = (first_index as usize + 15) * stride + offset + size * 4
                        <= data.len();
                    let expected_ok = in_range && stride / 4 >= size;
                    assert_eq!(
                        ok, expected_ok,
                        "size={size} stride={stride} first={first_index}"
                    );
                    if ok {
                        for lane in 0..16 {
                            for comp in 0..4usize {
                                assert_eq!(
                                    fast[2 + comp].to_array()[lane].to_bits(),
                                    slow[2 + comp].to_array()[lane].to_bits(),
                                    "size={size} stride={stride} first={first_index} \
                                     lane={lane} comp={comp}"
                                );
                            }
                        }
                    }
                }
            }
        }
        let attrib = ResolvedAttrib {
            slot: 0,
            enabled: true,
            generic: [0.0; 4],
            data_index: 0,
            size: 3,
            comp_size: 4,
            stride: 12,
            offset: 0,
            ty: constants::FLOAT,
            normalized: false,
            divisor: 0,
            is_float: true,
        };
        let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        assert!(!write_float_lanes_sequential(&attrib, &data, u32::MAX, &mut inputs));
        let unaligned = ResolvedAttrib { offset: 2, ..attrib };
        assert!(!write_float_lanes_sequential(&unaligned, &data, 0, &mut inputs));
    }

    #[test]
    fn lane_pattern_caches_only_full_periodic_batches() {
        // 24 vertices over 10 instances packs into full 16-lane batches that repeat every 3.
        assert_eq!(LanePattern::new(24, 10).period, 3);
        // 36 over 4 instances is 144 lanes, so the pattern repeats every 9 batches.
        assert_eq!(LanePattern::new(36, 4).period, 9);
        // 10 over 10 instances leaves a padded tail batch, so nothing may be cached.
        assert_eq!(LanePattern::new(10, 10).period, 0);
        assert_eq!(LanePattern::new(0, 5).period, 0);
        // A period past the cache bound falls back to classifying every batch.
        assert_eq!(LanePattern::new(17 * 16, 1).period, 0);
    }

    #[test]
    fn lane_pattern_matches_per_batch_classification() {
        for (len, group) in [(24usize, 10u32), (36, 7), (10, 10), (16, 3), (48, 2), (5, 5), (37, 4)]
        {
            let vertices: Vec<u32> = (0..len as u32).collect();
            let mut pattern = LanePattern::new(vertices.len(), group);
            let mut lane_indices = [0u32; 16];
            let mut filled = 0usize;
            let mut batch = 0usize;
            for _ in 0..group {
                let mut offset = 0;
                while offset < vertices.len() {
                    let take = (16 - filled).min(vertices.len() - offset);
                    lane_indices[filled..filled + take]
                        .copy_from_slice(&vertices[offset..offset + take]);
                    filled += take;
                    offset += take;
                    if filled == 16 {
                        let cached = pattern.classify(&lane_indices);
                        let direct = LaneRuns::classify(&lane_indices);
                        assert_eq!(
                            (cached.sequential, cached.halves),
                            (direct.sequential, direct.halves),
                            "len={len} group={group} batch={batch}"
                        );
                        batch += 1;
                        filled = 0;
                    }
                }
            }
        }
    }

    #[test]
    fn halves_float_fetch_matches_slow_bit_for_bit() {
        let floats: Vec<f32> = (0..512).map(|i| i as f32 * 0.25 - 2.0).collect();
        let data: Vec<u8> = floats.iter().flat_map(|value| value.to_le_bytes()).collect();
        for size in 1..=4usize {
            for stride in [4usize, 8, 12, 16, 20, 24, 28, 32, 36] {
                let offset = 4usize;
                let attrib = ResolvedAttrib {
                    slot: 2,
                    enabled: true,
                    generic: [0.0; 4],
                    data_index: 0,
                    size,
                    comp_size: 4,
                    stride,
                    offset,
                    ty: constants::FLOAT,
                    normalized: false,
                    divisor: 0,
                    is_float: true,
                };
                for (first, second) in [(0u32, 8u32), (3, 0), (1, 2)] {
                    let mut fast = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                    let mut slow = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                    let mut bases = [0usize; 16];
                    for lane in 0..8 {
                        bases[lane] = (first as usize + lane)
                            .saturating_mul(stride)
                            .saturating_add(offset);
                        bases[8 + lane] = (second as usize + lane)
                            .saturating_mul(stride)
                            .saturating_add(offset);
                    }
                    write_float_lanes_slow(&attrib, &data, &bases, &mut slow);
                    let ok = write_float_lanes_halves(&attrib, &data, first, second, &mut fast);
                    let in_range = (first as usize + 7)
                        .saturating_mul(stride)
                        .saturating_add(offset)
                        .saturating_add(size * 4)
                        <= data.len()
                        && (second as usize + 7)
                            .saturating_mul(stride)
                            .saturating_add(offset)
                            .saturating_add(size * 4)
                            <= data.len();
                    let step = stride / 4;
                    let supported = matches!(
                        (step, size),
                        (1, 1)
                            | (2, 2)
                            | (3, 3)
                            | (4, 4)
                            | (6, 3)
                            | (7, 3)
                            | (8, 3)
                            | (8, 2)
                            | (7, 1)
                            | (3, 2)
                            | (4, 3)
                            | (5, 3)
                    );
                    let expected_ok = in_range && step >= size && supported;
                    assert_eq!(
                        ok, expected_ok,
                        "size={size} stride={stride} first={first} second={second}"
                    );
                    if ok {
                        for lane in 0..16 {
                            for comp in 0..4usize {
                                assert_eq!(
                                    fast[2 + comp].to_array()[lane].to_bits(),
                                    slow[2 + comp].to_array()[lane].to_bits(),
                                    "size={size} stride={stride} first={first} second={second} \
                                     lane={lane} comp={comp}"
                                );
                            }
                        }
                    }
                }
            }
        }
        let attrib = ResolvedAttrib {
            slot: 0,
            enabled: true,
            generic: [0.0; 4],
            data_index: 0,
            size: 3,
            comp_size: 4,
            stride: 12,
            offset: 0,
            ty: constants::FLOAT,
            normalized: false,
            divisor: 0,
            is_float: true,
        };
        let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        assert!(!write_float_lanes_halves(&attrib, &data, u32::MAX, 0, &mut inputs));
        let unaligned = ResolvedAttrib { offset: 2, ..attrib };
        assert!(!write_float_lanes_halves(&unaligned, &data, 0, 1, &mut inputs));
    }

    #[test]
    fn append_clip_vertices_outcodes_match_clip_outcode() {
        let values = [
            0.0f32,
            -1.0,
            1.0,
            2.0,
            -2.0,
            1e-6,
            -1e-6,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.0,
            0.5,
            -0.5,
            3.0,
            -3.0,
            1e30,
        ];
        let mut outputs = vec![Lane16::zero(); CLIP_HEADER_FLOATS];
        outputs[0] = Lane16::from_array(values);
        outputs[1] = Lane16::from_array(core::array::from_fn(|i| values[15 - i]));
        outputs[2] = Lane16::from_array(core::array::from_fn(|i| values[(i * 3) % 16]));
        outputs[3] = Lane16::from_array(core::array::from_fn(|i| values[(i * 5) % 16]));
        for batch_len in [1usize, 5, 16] {
            let mut out = ClipVerts::new();
            out.begin(0);
            let mut codes = vec![0xAAu8; 16];
            append_clip_vertices(
                &outputs,
                batch_len,
                0,
                &mut out,
                Some(&mut codes[..batch_len]),
            );
            for lane in 0..batch_len {
                let at = lane * out.stride();
                assert_eq!(
                    codes[lane],
                    clip_outcode_at(out.flat(), at),
                    "lane={lane} batch_len={batch_len}"
                );
            }
            assert!(
                codes[batch_len..].iter().all(|&byte| byte == 0xAA),
                "wrote past batch_len={batch_len}"
            );
        }
    }

    #[test]
    fn fetches_float_attributes_with_unaligned_stride() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let mut data = vec![0xEEu8; 2];
        for vertex in 0..4u32 {
            data.extend_from_slice(&(vertex as f32 + 0.5).to_le_bytes());
            data.extend_from_slice(&(vertex as f32 * 2.0 + 0.25).to_le_bytes());
            data.extend_from_slice(&[0xAA, 0xBB]);
        }
        let buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &data);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 10, 2);
        ctx.enable_vertex_attrib_array(0);

        let indices = [0u32, 1, 2, 3, 100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let inputs = fetch_attribs(&ctx, vao, &[0], &indices, &[0u32; 16]);
        for lane in 0..4 {
            let vertex = lane as f32;
            assert_lane(&inputs, 0, lane, [vertex + 0.5, vertex * 2.0 + 0.25, 0.0, 1.0]);
        }
        assert_lane(&inputs, 0, 4, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn sub_image_updates_in_place_and_survives_rejection() {
        let mut ctx = context(GlApi::WebGl2);
        let texture = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, texture);
        let base: Vec<u8> = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&base),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let sub = [200u8, 201, 202, 203];
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            1,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &sub,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let read = move |ctx: &GlContext| {
            ctx.textures
                .get(&texture)
                .and_then(|texture| texture.copy_rgba8(0, 0))
                .expect("texture readback")
                .2
        };
        let pixels = read(&ctx);
        assert_eq!(&pixels[0..4], &base[0..4]);
        assert_eq!(&pixels[4..8], &sub);

        // An origin outside the level fails before the first write, so the texel survives.
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            2,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &sub,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        assert_eq!(&read(&ctx)[4..8], &sub);
    }

    fn depth_texture(ctx: &mut GlContext) -> u32 {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::DEPTH_COMPONENT16,
            8,
            8,
            constants::DEPTH_COMPONENT,
            constants::UNSIGNED_SHORT,
            None,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MAG_FILTER,
            constants::NEAREST as i32,
        );
        tex
    }

    #[test]
    fn depth_texture_round_trips_rendered_depth_and_samples_in_second_pass() {
        let mut ctx = context(GlApi::WebGl2);
        let depth = depth_texture(&mut ctx);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::TEXTURE_2D,
            depth,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );

        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        ctx.enable(constants::DEPTH_TEST);
        ctx.depth_func(constants::LESS);
        ctx.clear_depth(1.0);
        ctx.clear(constants::DEPTH_BUFFER_BIT);
        // Negative control: before the draw the attached texture holds the clear value.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);
        let mut depth_pixels = vec![0.0f32; 8 * 8];
        assert!(ctx
            .textures
            .get(&depth)
            .expect("depth texture")
            .copy_level_depth_f32(0, 0, &mut depth_pixels));
        assert!(depth_pixels.iter().all(|depth| *depth == 1.0));

        // Rendering writes 0.5 to every covered pixel, proving the plane is flushed.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);
        depth_pixels.fill(0.0);
        assert!(ctx
            .textures
            .get(&depth)
            .expect("depth texture")
            .copy_level_depth_f32(0, 0, &mut depth_pixels));
        let center = 4 * 8 + 4;
        assert!(
            (depth_pixels[center] - 0.5).abs() < 1e-3,
            "center depth {}",
            depth_pixels[center]
        );

        // Second pass samples the depth texture and writes depth into color.
        let sample = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_depth;\n\
             void main(){gl_FragColor=vec4(texture2D(u_depth,v_uv).r);}",
        );
        ctx.use_program(sample);
        let location = ctx.get_uniform_location(sample, "u_depth");
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, depth);
        ctx.uniform1i(location, 0);
        ctx.disable(constants::DEPTH_TEST);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        covering_triangle(&mut ctx);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixel = center_pixel(&mut ctx);
        assert!(
            (i32::from(pixel[0]) - 128).abs() <= 2,
            "sampled depth {}",
            pixel[0]
        );
    }

    #[test]
    fn float_framebuffer_preserves_hdr_values_above_one() {
        let mut ctx = context(GlApi::WebGl2);
        let texture = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, texture);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA32F,
            8,
            8,
            constants::RGBA,
            constants::FLOAT,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            texture,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_color(2.0, 1.5, 0.5, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);

        let mut floats = vec![0.0f32; 8 * 8 * 4];
        assert!(ctx
            .textures
            .get(&texture)
            .expect("float texture")
            .copy_level_rgba32f(0, 0, &mut floats));
        assert_eq!(&floats[0..4], &[2.0, 1.5, 0.5, 1.0]);

        // The 8-bit read path still clamps, proving the plane stayed float.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        assert_eq!(ctx.read_pixels(4, 4, 1, 1), vec![255, 255, 128, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn rgba16f_storage_charges_eight_bytes_per_texel() {
        let mut ctx = context(GlApi::WebGl2);
        let baseline = ctx.memory_used_bytes();
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let before_upload = ctx.memory_used_bytes();
        ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA16F, 2048, 1024);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&tex).expect("texture");
        assert_eq!(texture.level_bytes(0, 0), 16 * 1024 * 1024);
        assert_eq!(texture.byte_size(), 16 * 1024 * 1024);
        assert_eq!(ctx.memory_used_bytes() - before_upload, 16 * 1024 * 1024);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        ctx.delete_texture(tex);
        assert_eq!(ctx.memory_used_bytes(), baseline);
    }

    #[test]
    fn rgba16f_uploads_subimages_mipmaps_and_samples() {
        use crate::math::Lane4;
        use crate::texture::f16_to_f32;

        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let bits = [0x3c00u16, 0x0000, 0x3800, 0x4000];
        let bytes: Vec<u8> = bits.iter().flat_map(|b| b.to_le_bytes()).collect();
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA16F,
            1,
            1,
            constants::RGBA,
            constants::HALF_FLOAT,
            Some(&bytes),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&tex).expect("texture");
        assert_eq!(texture.level_format(0, 0), Some(TexFormat::Rgba16F));
        assert_eq!(texture.level_bytes(0, 0), 8);
        let mut floats = [0.0f32; 4];
        assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
        assert_eq!(floats, [1.0, 0.0, 0.5, 2.0]);

        let tex2 = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex2);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA16F,
            1,
            1,
            constants::RGBA,
            constants::FLOAT,
            Some(&rgba_bytes([0.5, -2.0, 0.0, 1.5])),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&tex2).expect("texture");
        assert_eq!(texture.level_bytes(0, 0), 8);
        let mut floats = [0.0f32; 4];
        assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
        assert_eq!(floats, [0.5, -2.0, 0.0, 1.5]);

        let sub_bits = [0x4000u16, 0xc000, 0x0001, 0x3c00];
        let sub: Vec<u8> = sub_bits.iter().flat_map(|b| b.to_le_bytes()).collect();
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::HALF_FLOAT,
            &sub,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&tex2).expect("texture");
        assert_eq!(texture.level_bytes(0, 0), 8);
        let mut floats = [0.0f32; 4];
        assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
        assert_eq!(floats, [2.0, -2.0, f16_to_f32(0x0001), 1.0]);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        let mip_tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, mip_tex);
        let mut bytes = Vec::new();
        for y in 0..4 {
            for x in 0..4 {
                let red = match (x % 2, y % 2) {
                    (0, 0) => 0.0,
                    (1, 0) => 1.0,
                    (0, 1) => 2.0,
                    _ => 4.0,
                };
                for c in [red, 0.0, 0.0, 1.0] {
                    let half = crate::texture::f32_to_f16(c);
                    bytes.extend_from_slice(&half.to_le_bytes());
                }
            }
        }
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA16F,
            4,
            4,
            constants::RGBA,
            constants::HALF_FLOAT,
            Some(&bytes),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&mip_tex).expect("texture");
        assert_eq!(texture.mip_count(), 3);
        assert_eq!(texture.level_bytes(0, 0), 16 * 8);
        assert_eq!(texture.level_bytes(0, 1), 4 * 8);
        assert_eq!(texture.level_bytes(0, 2), 8);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let sample = texture.sample_2d(&state, Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));
        assert_eq!(sample[0].to_f32s()[0], 1.75);
        assert_eq!(sample[3].to_f32s()[0], 1.0);
        let fetch = texture.texel_fetch_2d(
            Lane4::splat_f32(1.0),
            Lane4::splat_f32(0.0),
            Lane4::zero(),
        );
        assert_eq!(fetch[0].to_f32s()[0], 1.0);
        assert_eq!(fetch[3].to_f32s()[0], 1.0);
    }

    #[test]
    fn rgba16f_fbo_round_trip_evicts_to_half_storage_and_resamples() {
        use crate::math::Lane4;

        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA16F,
            2,
            2,
            constants::RGBA,
            constants::HALF_FLOAT,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        let prog = solid_program(&mut ctx, 1.25, 0.5, -0.75, 1.0);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 2, 2);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // Unbinding leaves the Rgba32F plane pending until a sync or sample uploads it.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);
        let texture = ctx.textures.get(&tex).expect("texture");
        assert_eq!(texture.level_format(0, 0), Some(TexFormat::Rgba16F));
        assert_eq!(texture.level_bytes(0, 0), 2 * 2 * 8);
        let mut floats = vec![0.0f32; 16];
        assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
        assert_eq!(&floats[0..4], &[1.25, 0.5, -0.75, 1.0]);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        ctx.evict_inactive_fbo_targets(None);
        assert!(ctx.framebuffers.get(&fbo).expect("fbo").target_evicted);
        assert_eq!(ctx.framebuffers.get(&fbo).expect("fbo").target.byte_size(), 0);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        let bytes = ctx.read_pixels_typed(0, 0, 1, 1, constants::RGBA, constants::FLOAT);
        let got: [f32; 4] =
            core::array::from_fn(|i| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()));
        assert_eq!(got, [1.25, 0.5, -0.75, 1.0]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        assert_eq!(ctx.textures.get(&tex).expect("texture").level_bytes(0, 0), 32);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);
        let texture = ctx.textures.get(&tex).expect("texture");
        let state = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let sample = texture.sample_2d(&state, Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));
        assert_eq!(sample[0].to_f32s()[0], 1.25);
        assert_eq!(sample[1].to_f32s()[0], 0.5);
        assert_eq!(sample[2].to_f32s()[0], -0.75);
        assert_eq!(sample[3].to_f32s()[0], 1.0);
    }

    #[test]
    fn mrt_writes_and_reads_both_attachments_independently() {
        let mut ctx = context(GlApi::WebGl1);
        let color0 = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, color0);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let color1 = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, color1);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA32F,
            8,
            8,
            constants::RGBA,
            constants::FLOAT,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            color0,
            0,
        );
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT1,
            constants::TEXTURE_2D,
            color1,
            0,
        );
        ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::COLOR_ATTACHMENT1]);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );

        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){\n\
             gl_FragData[0]=vec4(1.0,0.0,0.0,1.0);\n\
             gl_FragData[1]=vec4(0.0,1.0,0.5,1.0);\n}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);

        let center = (4 * 8 + 4) * 4;
        let (_, _, bytes) = ctx
            .textures
            .get(&color0)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("color0 readback");
        assert_eq!(&bytes[center..center + 4], &[255, 0, 0, 255]);
        let mut floats = vec![0.0f32; 8 * 8 * 4];
        assert!(ctx
            .textures
            .get(&color1)
            .expect("color1")
            .copy_level_rgba32f(0, 0, &mut floats));
        assert_eq!(&floats[center..center + 4], &[0.0, 1.0, 0.5, 1.0]);
    }

    /// The default framebuffer advertises one color buffer, so extra MRT outputs are dropped
    /// there and only the bound FBO's `drawBuffers` mapping decides where a plane lands.
    #[test]
    fn maplibre_redeclaration_and_mrt_outputs_draw_through_gl() {
        let mut ctx = context(GlApi::WebGl2);
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){gl_Position=vec4(a_pos,0.0,1.0);}
"#;
        let maplibre_fs = r#"#version 300 es
precision highp float;
out vec4 fragColor;
out highp vec4 fragColor;
void main(){fragColor=vec4(1.0,0.0,0.0,1.0);}
"#;
        let prog = link(&mut ctx, vs, maplibre_fs);
        let outputs = ctx
            .programs
            .get(&prog)
            .and_then(|program| program.compiled.as_ref())
            .expect("compiled")
            .fs
            .reflection
            .color_output_count;
        assert_eq!(outputs, 1);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

        let mrt_fs = r#"#version 300 es
precision highp float;
out vec4 c0;
out vec4 c1;
out vec4 c2;
out vec4 c3;
void main(){
  c0=vec4(1.0,0.0,0.0,1.0);
  c1=vec4(0.0,1.0,0.0,1.0);
  c2=vec4(0.0,0.0,1.0,1.0);
  c3=vec4(0.5,0.5,0.5,1.0);
}
"#;
        let mrt = link(&mut ctx, vs, mrt_fs);
        let outputs = ctx
            .programs
            .get(&mrt)
            .and_then(|program| program.compiled.as_ref())
            .expect("compiled")
            .fs
            .reflection
            .color_output_count;
        assert_eq!(outputs, 4);
        // The default framebuffer has one color buffer, so the extra planes are dropped.
        ctx.use_program(mrt);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

        let mut textures = Vec::new();
        for _ in 0..4 {
            let texture = ctx.create_texture();
            ctx.bind_texture(constants::TEXTURE_2D, texture);
            ctx.tex_image_2d(
                constants::TEXTURE_2D,
                0,
                constants::RGBA8,
                8,
                8,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                None,
            );
            textures.push(texture);
        }
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        for (index, texture) in textures.iter().enumerate() {
            ctx.framebuffer_texture_2d(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0 + index as u32,
                constants::TEXTURE_2D,
                *texture,
                0,
            );
        }
        ctx.draw_buffers(&[
            constants::COLOR_ATTACHMENT0,
            constants::COLOR_ATTACHMENT1,
            constants::COLOR_ATTACHMENT2,
            constants::COLOR_ATTACHMENT3,
        ]);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);

        let center = (4 * 8 + 4) * 4;
        let want = [
            [255u8, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [128, 128, 128, 255],
        ];
        for (index, texture) in textures.iter().enumerate() {
            let (_, _, bytes) = ctx
                .textures
                .get(texture)
                .and_then(|texture| texture.copy_rgba8(0, 0))
                .expect("color readback");
            assert_eq!(&bytes[center..center + 4], &want[index], "attachment {index}");
        }
    }

    #[test]
    fn incomplete_framebuffer_rejects_draw_clear_and_read() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
        );
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);
        assert!(ctx.read_pixels(0, 0, 1, 1).is_empty());
        assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);

        // A 0x0 attachment is incomplete as well.
        let empty = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, empty);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            0,
            0,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            empty,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
        );

        // Negative control: the default framebuffer still draws and clears.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn rejects_invalid_depth_viewport_and_blend_factors() {
        let mut ctx = context(GlApi::WebGl1);
        ctx.depth_range(0.8, 0.2);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.depth_range(0.2, 0.8);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        ctx.viewport(0, 0, -1, 1);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        ctx.viewport(0, 0, 1, 1);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        ctx.blend_func(constants::ONE, constants::SRC_ALPHA_SATURATE);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        ctx.blend_func_separate(
            constants::ONE,
            constants::SRC_ALPHA_SATURATE,
            constants::ONE,
            constants::ZERO,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        ctx.blend_func_separate(
            constants::ONE,
            constants::ZERO,
            constants::ONE,
            constants::SRC_ALPHA_SATURATE,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        // `SRC_ALPHA_SATURATE` stays a valid source factor.
        ctx.blend_func(constants::SRC_ALPHA_SATURATE, constants::ZERO);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn budget_rejects_oversized_uploads_and_resize_without_mutating() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            depth: true,
            max_memory_bytes: 4096,
            ..ContextConfig::default()
        })
        .expect("context");
        let texture = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, texture);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            64,
            64,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.textures.get(&texture).expect("texture").byte_size(), 0);

        // Negative control: an upload inside the budget still succeeds.
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.textures.get(&texture).expect("texture").byte_size(), 8 * 8 * 4);

        assert!(ctx.resize(64, 64).is_err());
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.dimensions(), (8, 8));
    }

    fn make_context(
        width: u32,
        height: u32,
        api: GlApi,
        depth: bool,
        alpha: bool,
        budget: usize,
    ) -> GlContext {
        GlContext::new(ContextConfig {
            width,
            height,
            api,
            depth,
            stencil: false,
            alpha,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: budget,
        })
        .expect("context")
    }

    fn fs_offset_of(ctx: &GlContext, prog: u32, name: &str) -> usize {
        ctx.programs
            .get(&prog)
            .and_then(|program| program.compiled.as_ref())
            .and_then(|compiled| compiled.uniforms.iter().find(|uniform| uniform.name == name))
            .and_then(|uniform| uniform.fs_offset)
            .expect("fs uniform offset") as usize
    }

    const ES3_VS: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    const ES3_VS_UV: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        out vec2 v_uv;\nvoid main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}";

    #[test]
    fn blit_out_of_range_source_rect_is_clipped() {
        let mut ctx = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
        ctx.clear_color(0.0, 1.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        // An 8-wide source rect over a 4-wide target used to panic in target.rs.
        ctx.blit_framebuffer(
            0,
            0,
            8,
            4,
            0,
            0,
            4,
            4,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(&ctx.framebuffer_rgba8()[0..4], &[0, 255, 0, 255]);
    }

    #[test]
    fn blit_extent_overflow_sets_invalid_value() {
        let mut ctx = context(GlApi::WebGl2);
        // `i32::MAX - (-1)` overflows i32; it must be rejected, not wrapped or panicked.
        ctx.blit_framebuffer(
            -1,
            0,
            i32::MAX,
            1,
            0,
            0,
            4,
            4,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn blit_huge_rect_does_not_allocate_a_huge_snapshot() {
        let mut ctx = make_context(1, 1, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let before = ctx.memory_used_bytes();
        ctx.blit_framebuffer(
            0,
            0,
            4096,
            4096,
            0,
            0,
            4096,
            4096,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.memory_used_bytes(), before, "snapshot clamps to the 1x1 source");
    }

    #[test]
    fn mat4_vertex_attribute_delivers_all_four_columns() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin mat4 a_m;\nin vec3 a_pos;\n\
             out vec4 v1;\nvoid main(){v1=a_m[1];gl_Position=vec4(a_pos,1.0);}",
            "#version 300 es\nprecision highp float;\nin vec4 v1;\nout vec4 fragColor;\n\
             void main(){fragColor=v1;}",
        );
        let m_loc = ctx.get_attrib_location(prog, "a_m");
        let pos_loc = ctx.get_attrib_location(prog, "a_pos");
        assert!(m_loc >= 0 && pos_loc >= 0, "missing attribute locations");
        let stride = (16 + 3) * 4;
        let positions = [[-1.0f32, -1.0, 0.0], [3.0, -1.0, 0.0], [-1.0, 3.0, 0.0]];
        let mut data = Vec::new();
        for position in positions {
            for col in 0..4 {
                for row in 0..4 {
                    let value = if col == row { 1.0f32 } else { 0.0 };
                    data.extend_from_slice(&value.to_le_bytes());
                }
            }
            for value in position {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &data);
        for col in 0..4u32 {
            let loc = m_loc as u32 + col;
            ctx.vertex_attrib_pointer(loc, 4, constants::FLOAT, false, stride, col as usize * 16);
            ctx.enable_vertex_attrib_array(loc);
        }
        ctx.vertex_attrib_pointer(pos_loc as u32, 3, constants::FLOAT, false, stride, 64);
        ctx.enable_vertex_attrib_array(pos_loc as u32);
        ctx.use_program(prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 0], "a_m[1] is column 1");
    }

    fn bind_block(ctx: &mut GlContext, prog: u32, point: u32, data: &[f32]) -> u32 {
        let ubo = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        let bytes: Vec<u8> = data.iter().flat_map(|value| value.to_le_bytes()).collect();
        ctx.buffer_data(constants::UNIFORM_BUFFER, &bytes);
        let block = ctx.get_uniform_block_index(prog, "Block");
        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, point, ubo);
        ctx.uniform_block_binding(prog, block, point);
        ubo
    }

    #[test]
    fn std140_float_array_reads_the_std140_stride() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS,
            "#version 300 es\nprecision highp float;\nuniform Block { float w[4]; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(w[1],0.0,0.0,1.0);}",
        );
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        let data = [0.25f32, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.75, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
        bind_block(&mut ctx, prog, 2, &data);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let off = fs_offset_of(&ctx, prog, "Block.w");
        let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
        assert_eq!(fs[off], 0.25);
        assert_eq!(fs[off + 4], 0.5, "w[1] sits at the std140 stride");
        assert_eq!(fs[off + 8], 0.75);
        assert_eq!(fs[off + 12], 1.0);
    }

    #[test]
    fn std140_vec3_array_reads_padded_elements() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS,
            "#version 300 es\nprecision highp float;\nuniform Block { vec3 v[2]; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(v[1],1.0);}",
        );
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        let data = [1.0f32, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 0.0];
        bind_block(&mut ctx, prog, 2, &data);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let off = fs_offset_of(&ctx, prog, "Block.v");
        let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
        assert_eq!(&fs[off..off + 3], &[1.0, 2.0, 3.0]);
        assert_eq!(&fs[off + 4..off + 7], &[4.0, 5.0, 6.0], "v[1] at the padded stride");
    }

    #[test]
    fn std140_mat3_reads_padded_columns() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS,
            "#version 300 es\nprecision highp float;\nuniform Block { mat3 m; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(m[1],1.0);}",
        );
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        // Each std140 matrix column is padded to four floats.
        let data = [1.0f32, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 0.0, 7.0, 8.0, 9.0, 0.0];
        bind_block(&mut ctx, prog, 2, &data);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let off = fs_offset_of(&ctx, prog, "Block.m");
        let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
        assert_eq!(&fs[off..off + 3], &[1.0, 2.0, 3.0]);
        assert_eq!(&fs[off + 4..off + 7], &[4.0, 5.0, 6.0], "column 1 is padded to 4");
        assert_eq!(&fs[off + 8..off + 11], &[7.0, 8.0, 9.0], "column 2 is padded to 4");
    }

    #[test]
    fn bind_buffer_base_uses_the_live_size_after_growth() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS,
            "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
        );
        let ubo = ctx.create_buffer();
        let block = ctx.get_uniform_block_index(prog, "Block");
        // Bind the empty buffer first, then grow it, the wrapper pattern that used to fail.
        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 3, ubo);
        ctx.uniform_block_binding(prog, block, 3);
        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([1.0, 0.0, 0.0, 1.0]));
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let off = fs_offset_of(&ctx, prog, "Block.tint");
        let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
        assert_eq!(&fs[off..off + 4], &[1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn uniform_block_members_have_no_location() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS,
            "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
        );
        assert_eq!(ctx.get_uniform_location(prog, "Block.tint"), -1);
    }

    #[test]
    fn attached_texture_resize_refreshes_the_framebuffer() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(ctx.check_framebuffer_status(constants::FRAMEBUFFER), constants::FRAMEBUFFER_COMPLETE);
        // Reallocate the attached level to 8x8; the FBO must follow.
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.check_framebuffer_status(constants::FRAMEBUFFER), constants::FRAMEBUFFER_COMPLETE);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let pixels = ctx.read_pixels(0, 0, 8, 8);
        let red = pixels.chunks_exact(4).filter(|px| px == &[255, 0, 0, 255]).count();
        assert_eq!(red, 64, "the whole 8x8 attachment must render");
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        assert_eq!(ctx.textures.get(&tex).expect("texture").base_dims(), (8, 8));
    }

    #[test]
    fn sub_image_survives_a_partial_draw() {
        let mut ctx = context(GlApi::WebGl1);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let green = [0u8, 255, 0, 255].repeat(4 * 4);
        // Attach the texture first, so the FBO shadow starts black and must follow the patch.
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &green,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        let mut verts = Vec::new();
        let quad = [(0.0f32, -1.0f32), (1.0, -1.0), (0.0, 1.0), (0.0, 1.0), (1.0, -1.0), (1.0, 1.0)];
        for (x, y) in quad {
            verts.extend_from_slice(&x.to_le_bytes());
            verts.extend_from_slice(&y.to_le_bytes());
        }
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.use_program(prog);
        // Draw only the right half; the left-half sub-image must survive.
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        // A sub-image yoffset of 0 is the GL bottom row, so the patch covers GL y 0..4.
        assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![0, 255, 0, 255]);
        assert_eq!(ctx.read_pixels(6, 1, 1, 1), vec![255, 0, 0, 255]);
    }

    #[test]
    fn new_rejects_oversized_framebuffer_before_allocating() {
        let err = GlContext::new(ContextConfig {
            width: 4096,
            height: 4096,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        });
        assert!(err.is_err(), "4096x4096 RGBA8 + depth is 134 MiB, over the 32 MiB budget");
    }

    #[test]
    fn cube_map_storage_charges_all_six_faces() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_CUBE_MAP, tex);
        ctx.tex_storage_2d(constants::TEXTURE_CUBE_MAP, 12, constants::RGBA8, 2048, 2048);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    }

    #[test]
    fn tex_storage_huge_level_count_is_rejected_immediately() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_storage_2d(constants::TEXTURE_2D, i32::MAX, constants::RGBA8, 1, 1);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn draw_after_buffer_delete_is_invalid_operation() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}",
        );
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut verts = Vec::new();
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
            verts.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.delete_buffer(vbo);
        ctx.use_program(prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    }

    #[test]
    fn delete_texture_detaches_and_makes_fbo_incomplete() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.delete_texture(tex);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
        );
    }

    #[test]
    fn mip_filter_without_chain_is_complete_attachment_but_samples_black() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS_UV,
            "#version 300 es\nprecision highp float;\nuniform sampler2D u_tex;\n\
             in vec2 v_uv;\nout vec4 fragColor;\nvoid main(){fragColor=texture(u_tex,v_uv);}",
        );
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let red = [255u8, 0, 0, 255].repeat(4);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&red),
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        // Negative control: the default NEAREST filter is complete.
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::LINEAR_MIPMAP_LINEAR as i32,
        );
        // A mipmapped render target without a chain is still a complete attachment.
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        // Sampling it before generateMipmap is incomplete, so it samples transparent black.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        let location = ctx.get_uniform_location(prog, "u_tex");
        ctx.uniform1i(location, 0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255]);
        // After generating the chain the texture is complete and samples red.
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    }

    #[test]
    fn incomplete_texture_samples_transparent_black() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS_UV,
            "#version 300 es\nprecision highp float;\nuniform sampler2D u_tex;\n\
             in vec2 v_uv;\nout vec4 fragColor;\nvoid main(){fragColor=texture(u_tex,v_uv);}",
        );
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let red = [255u8, 0, 0, 255].repeat(4);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&red),
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::LINEAR_MIPMAP_LINEAR as i32,
        );
        let loc = ctx.get_uniform_location(prog, "u_tex");
        ctx.uniform1i(loc, 0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255], "incomplete samples black");
        // Negative control: a complete filter binds the texture and samples red.
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    }

    #[test]
    fn alpha_false_drawing_buffer_is_opaque() {
        let mut opaque =
            make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
        let mut alpha = make_context(4, 4, GlApi::WebGl1, false, true, DEFAULT_MAX_MEMORY_BYTES);
        opaque.clear(constants::COLOR_BUFFER_BIT);
        alpha.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(opaque.framebuffer_rgba8()[3], 255, "alpha:false clears opaque");
        assert_eq!(alpha.framebuffer_rgba8()[3], 0, "alpha:true keeps alpha");
        assert_ne!(opaque.framebuffer_rgba8(), alpha.framebuffer_rgba8());
    }

    #[test]
    fn advertised_texture_size_is_allocatable() {
        let mut ctx = context(GlApi::WebGl1);
        let n = match ctx.get_parameter(constants::MAX_TEXTURE_SIZE) {
            ParameterValue::Int(value) => value as u32,
            other => panic!("unexpected MAX_TEXTURE_SIZE {other:?}"),
        };
        // 32 MiB leaves a 16 MiB half-budget, so the largest pow2 RGBA8 side is 2048.
        assert_eq!(n, 2048);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            n as i32,
            n as i32,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn advertised_limits_are_pow2_and_report_alignments() {
        let mut ctx = context(GlApi::WebGl2);
        assert_eq!(
            ctx.get_parameter(constants::MAX_TEXTURE_SIZE),
            ParameterValue::Int(2048)
        );
        assert_eq!(
            ctx.get_parameter(constants::MAX_RENDERBUFFER_SIZE),
            ParameterValue::Int(2048)
        );
        assert_eq!(
            ctx.get_parameter(constants::MAX_CUBE_MAP_TEXTURE_SIZE),
            ParameterValue::Int(512)
        );
        assert_eq!(
            ctx.get_parameter(constants::MAX_VIEWPORT_DIMS),
            ParameterValue::Ints(vec![2048, 2048])
        );
        assert_eq!(
            ctx.get_parameter(constants::UNPACK_ALIGNMENT),
            ParameterValue::Int(4)
        );
        assert_eq!(ctx.get_parameter(constants::PACK_ALIGNMENT), ParameterValue::Int(4));
    }

    #[test]
    fn rasterizer_scratch_oom_sets_out_of_memory() {
        let budget = 5 * 1024 * 1024;
        let mut ctx = make_context(1024, 1024, GlApi::WebGl1, false, true, budget);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        // Every triangle spans the whole viewport, so the tile bins explode past the cap.
        let mut verts = Vec::new();
        let corners = [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0)];
        let count = 10_500usize;
        for i in 0..count {
            let (x, y) = corners[i % 3];
            verts.extend_from_slice(&x.to_le_bytes());
            verts.extend_from_slice(&y.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.use_program(prog);
        let before = ctx.memory_used_bytes();
        ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, count as i32);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.memory_used_bytes(), before, "rejected draw retains no scratch");
    }

    #[test]
    fn oversized_shader_source_is_rejected() {
        let mut ctx = context(GlApi::WebGl1);
        let shader = ctx.create_shader(constants::VERTEX_SHADER);
        let huge = "a".repeat(MAX_SHADER_SOURCE_BYTES + 1);
        ctx.shader_source(shader, &huge);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn live_object_cap_rejects_new_objects() {
        let mut ctx = context(GlApi::WebGl1);
        let start = ctx.live_object_count();
        for _ in start..MAX_LIVE_OBJECTS {
            assert_ne!(ctx.create_buffer(), 0);
        }
        assert_eq!(ctx.create_buffer(), 0);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    }

    /// Links a solid-color program and returns its id.
    fn solid_program(ctx: &mut GlContext, r: f32, g: f32, b: f32, a: f32) -> u32 {
        link(
            ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            &format!(
                "precision mediump float;\nvoid main(){{gl_FragColor=vec4({r},{g},{b},{a});}}"
            ),
        )
    }

    #[test]
    fn webgl1_npot_render_target_is_complete_and_draws() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 3, 3);

        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            3,
            3,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        // WebGL 1 NPOT render targets must be complete even with Repeat/Linear sampling.
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![255, 0, 0, 255]);
    }

    #[test]
    fn r2_render_to_texture_orientation() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );

        // Draw red to the bottom half of the FBO (clip-space y in [-1, 0]).
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut vertices = Vec::new();
        for value in [
            -1.0f32, -1.0, 1.0, -1.0, -1.0, 0.0, -1.0, 0.0, 1.0, -1.0, 1.0, 0.0,
        ] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.viewport(0, 0, 4, 4);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // The GL bottom row reads back red.
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
        // The texture stores that bottom row at level row 0.
        let mut bytes = vec![0u8; 4 * 4 * 4];
        assert!(ctx
            .textures
            .get(&tex)
            .expect("texture")
            .copy_level_rgba8(0, 0, &mut bytes));
        assert_eq!(&bytes[0..4], &[255, 0, 0, 255], "level row 0 is not the GL bottom row");

        // A second pass samples the texture: v=0.25 is red, v=0.75 is the clear color.
        let sample = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform sampler2D u_tex;\nuniform float u_v;\n\
             void main(){gl_FragColor=texture2D(u_tex,vec2(0.5,u_v));}",
        );
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.viewport(0, 0, 8, 8);
        ctx.use_program(sample);
        covering_triangle(&mut ctx);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.uniform1i(ctx.get_uniform_location(sample, "u_tex"), 0);
        let v = ctx.get_uniform_location(sample, "u_v");
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform1f(v, 0.25);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255], "v=0.25 must sample red");
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform1f(v, 0.75);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255], "v=0.75 must sample the clear color");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn sampler_object_completeness_uses_bound_sampler_state() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS_UV,
            "#version 300 es\nprecision highp float;\nuniform sampler2D u_tex;\n\
             in vec2 v_uv;\nout vec4 fragColor;\nvoid main(){fragColor=texture(u_tex,v_uv);}",
        );
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let red = [255u8, 0, 0, 255].repeat(4);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&red),
        );
        // The texture's own sampler is complete without mips.
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::LINEAR as i32,
        );
        let location = ctx.get_uniform_location(prog, "u_tex");
        ctx.uniform1i(location, 0);

        // A bound sampler object requiring mips makes the texture incomplete.
        let sampler = ctx.create_sampler();
        ctx.sampler_parameteri(
            sampler,
            constants::TEXTURE_MIN_FILTER,
            constants::LINEAR_MIPMAP_LINEAR as i32,
        );
        ctx.bind_sampler(0, sampler);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255], "sampler object was ignored");

        // Negative control: unbinding the sampler object falls back to the texture's filter.
        ctx.bind_sampler(0, 0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn alpha_false_draw_forces_opaque_without_a_per_draw_scan() {
        let mut ctx = make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 0.0);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let pixel = ctx.read_pixels(2, 2, 1, 1);
        assert_eq!(pixel, vec![255, 0, 0, 255], "alpha:false draw left a translucent alpha");
    }

    #[test]
    fn alpha_false_blit_forces_opaque_only_over_the_destination_rect() {
        let mut ctx = make_context(4, 4, GlApi::WebGl2, false, false, DEFAULT_MAX_MEMORY_BYTES);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.clear_color(1.0, 0.0, 0.0, 0.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, 0);
        ctx.blit_framebuffer(
            0,
            0,
            2,
            2,
            0,
            0,
            2,
            2,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
        assert_eq!(ctx.read_pixels(3, 3, 1, 1), vec![0, 0, 0, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn end_frame_clears_only_without_preserve_drawing_buffer() {
        let config = |preserve| ContextConfig {
            width: 4,
            height: 4,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: preserve,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        };
        let mut discard = GlContext::new(config(false)).expect("context");
        discard.clear_color(1.0, 0.0, 0.0, 1.0);
        discard.clear(constants::COLOR_BUFFER_BIT);
        discard.end_frame();
        assert!(discard.framebuffer_rgba8().iter().all(|b| *b == 0));
        discard.default_target.materialize_all();
        assert!(discard
            .default_target
            .depth
            .as_ref()
            .expect("depth")
            .iter()
            .all(|d| *d == 1.0));

        let mut keep = GlContext::new(config(true)).expect("context");
        keep.clear_color(1.0, 0.0, 0.0, 1.0);
        keep.clear(constants::COLOR_BUFFER_BIT);
        keep.end_frame();
        assert_eq!(&keep.framebuffer_rgba8()[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn tex_image_2d_on_level_one_preserves_pending_fbo_draw() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            1,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 4, 4);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);

        // Redefining level 1 must flush the pending level-0 draw, not discard it.
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            1,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
    }

    #[test]
    fn generate_mipmap_uses_fresh_level_zero_from_pending_fbo_draw() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 4, 4);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);

        // The FBO is still bound: generateMipmap must flush the draw into level 0 first.
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let mut mip1 = vec![0u8; 2 * 2 * 4];
        assert!(ctx
            .textures
            .get(&tex)
            .expect("texture")
            .copy_level_rgba8(0, 1, &mut mip1));
        assert_eq!(&mip1[0..4], &[255, 0, 0, 255], "mip 1 used a stale level 0");
    }

    #[test]
    fn copy_tex_sub_image_2d_into_attached_texture_survives_next_sync() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );

        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // A scissored clear that excludes the copied texel marks the FBO dirty.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.enable(constants::SCISSOR_TEST);
        ctx.scissor(1, 1, 3, 3);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.disable(constants::SCISSOR_TEST);
        // Binding away leaves the shadow dirty until a sync or sample uploads it.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);

        let mut bytes = vec![0u8; 4 * 4 * 4];
        assert!(ctx
            .textures
            .get(&tex)
            .expect("texture")
            .copy_level_rgba8(0, 0, &mut bytes));
        assert_eq!(&bytes[0..4], &[255, 0, 0, 255], "sync reverted the copied texel");
        // The scissored clear covered GL y 1..4 and x 1..4, i.e. level row 1, column 1.
        assert_eq!(&bytes[20..24], &[0, 0, 0, 255]);
    }

    #[test]
    fn webgl1_npot_generate_mipmap_is_invalid_operation() {
        let mut ctx = context(GlApi::WebGl1);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            3,
            3,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[0u8; 3 * 3 * 4]),
        );
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        // Negative control: a power-of-two texture still generates mips.
        let pot = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, pot);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn memory_counter_matches_the_object_graph_and_charges_programs() {
        let mut ctx = context(GlApi::WebGl1);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        let before = ctx.memory_used_bytes();
        for _ in 0..1000 {
            let buffer = ctx.create_buffer();
            ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
            ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 64]);
        }
        assert_eq!(
            ctx.memory_used_bytes() - before,
            1000 * (size_of::<BufferObject>() + 64)
        );
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        let _prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        assert!(ctx.memory_used_bytes() > before + 1000 * 64);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    /// Inactive FBO shadows stay capped and are evicted to make room for an allocation: binding
    /// keeps at most 8 MiB, and a request that cannot fit drops the rest after syncing.
    #[test]
    fn inactive_fbo_targets_are_evicted_before_an_allocation_fails() {
        const MIB: usize = 1024 * 1024;
        // Four 512x512 RGBA16F render targets: 2 MiB of texture plus a 4 MiB RGBA32F
        // shadow each. Binding away keeps at most 8 MiB of inactive shadows.
        let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, 27 * MIB);
        let colors = [[1.0f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 0.0]];
        let mut fbos = Vec::new();
        for color in colors {
            let tex = ctx.create_texture();
            ctx.bind_texture(constants::TEXTURE_2D, tex);
            ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA16F, 512, 512);
            assert_eq!(ctx.get_error(), constants::NO_ERROR);
            let fbo = ctx.create_framebuffer();
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
            ctx.framebuffer_texture_2d(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                constants::TEXTURE_2D,
                tex,
                0,
            );
            assert_eq!(
                ctx.check_framebuffer_status(constants::FRAMEBUFFER),
                constants::FRAMEBUFFER_COMPLETE
            );
            ctx.viewport(0, 0, 512, 512);
            let prog = solid_program(&mut ctx, color[0], color[1], color[2], 1.0);
            ctx.use_program(prog);
            covering_triangle(&mut ctx);
            ctx.draw_arrays(constants::TRIANGLES, 0, 3);
            assert_eq!(ctx.get_error(), constants::NO_ERROR);
            fbos.push(fbo);
        }
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        let retained: usize = ctx
            .framebuffers
            .values()
            .map(|fbo| fbo.target.byte_size())
            .sum();
        let evicted = ctx
            .framebuffers
            .values()
            .filter(|fbo| fbo.target_evicted)
            .count();
        assert_eq!(evicted, 2, "the 8 MiB inactive cap must drop two shadows");
        assert_eq!(retained, 2 * 4 * MIB, "two 4 MiB shadows stay retained");
        // A single-level 2048x1536 RGBA8 texture needs 12 MiB; with the retained shadows it
        // cannot fit the 27 MiB budget until eviction frees them.
        const PROBE_BYTES: usize = 2048 * 1536 * 4;
        let used = ctx.memory_used_bytes();
        assert!(used + PROBE_BYTES > ctx.max_memory_bytes, "used {used}");

        let probe = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, probe);
        ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 2048, 1536);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "eviction must free the allocation");
        assert!(ctx.memory_used_bytes() <= ctx.max_memory_bytes);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        let evicted = ctx.framebuffers.values().filter(|fbo| fbo.target_evicted).count();
        assert_eq!(evicted, 4, "every inactive target must be dropped");
        assert!(ctx.framebuffers.values().all(|fbo| fbo.target.byte_size() == 0));

        // Freeing the probe leaves room to rebuild each target from its attachment.
        ctx.delete_texture(probe);
        for (fbo, color) in fbos.iter().zip(colors) {
            ctx.bind_framebuffer(constants::FRAMEBUFFER, *fbo);
            let want = [color[0] as u8 * 255, color[1] as u8 * 255, color[2] as u8 * 255, 255];
            assert_eq!(ctx.read_pixels(0, 0, 1, 1), want.to_vec(), "fbo {fbo}");
            assert_eq!(ctx.read_pixels(511, 511, 1, 1), want.to_vec(), "fbo {fbo}");
            assert_eq!(ctx.get_error(), constants::NO_ERROR);
            assert!(!ctx.framebuffers.get(fbo).expect("fbo").target_evicted);
        }
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    #[test]
    fn create_refuses_objects_past_the_memory_budget() {
        let roomy = make_context(1, 1, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
        let target_bytes = roomy.memory_used_bytes();
        drop(roomy);
        // Room for two empty programs and eight spare bytes, but not a third program.
        let budget = target_bytes + 2 * program_object_bytes() + 8;
        let mut ctx = make_context(1, 1, GlApi::WebGl1, false, false, budget);
        let first = ctx.create_program();
        let second = ctx.create_program();
        assert_ne!(first, 0);
        assert_ne!(second, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let used = ctx.memory_used_bytes();
        assert_eq!(used, target_bytes + 2 * program_object_bytes());

        // Empty programs must not creep past a cap this small one allocation at a time.
        assert_eq!(ctx.create_program(), 0);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.memory_used_bytes(), used, "a refused create drifted the counter");
        assert!(ctx.memory_used_bytes() <= ctx.max_memory_bytes);

        // The same guard covers every registry, not just programs.
        assert_eq!(ctx.create_vertex_array(), 0);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.create_texture(), 0);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.memory_used_bytes(), used);

        // Freeing a program makes room again: the cap is a live budget, not a latch.
        ctx.delete_program(first);
        let third = ctx.create_program();
        assert_ne!(third, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.memory_used_bytes(), used);
        assert!(ctx.memory_used_bytes() <= ctx.max_memory_bytes);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        // A default 32 MiB cap binds before the live-object limit, so empty programs cannot
        // creep past it one allocation at a time.
        let mut roomy = context(GlApi::WebGl1);
        let mut created = 0usize;
        while roomy.create_program() != 0 {
            created += 1;
            assert!(roomy.memory_used_bytes() <= roomy.max_memory_bytes, "passed the cap");
        }
        assert_eq!(roomy.get_error(), constants::OUT_OF_MEMORY);
        assert!(created < MAX_LIVE_OBJECTS, "created {created} empty programs inside the cap");
        assert_eq!(roomy.memory_used_bytes(), scan_memory(&roomy));
    }

    #[test]
    fn bind_attrib_location_enforces_the_name_limit_and_the_budget() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = ctx.create_program();
        let oversized = "a".repeat(MAX_PROGRAM_IDENTIFIER_BYTES + 1);
        let before = ctx.memory_used_bytes();
        ctx.bind_attrib_location(prog, 0, &oversized);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        assert!(ctx.programs.get(&prog).expect("program").bound_attribs.is_empty());
        assert_eq!(ctx.memory_used_bytes(), before, "a rejected name was charged");

        // The longest legal identifier still has to fit the remaining budget.
        let roomy = make_context(1, 1, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
        let target_bytes = roomy.memory_used_bytes();
        drop(roomy);
        let budget = target_bytes + program_object_bytes() + 16;
        let mut tight = make_context(1, 1, GlApi::WebGl1, false, false, budget);
        let prog = tight.create_program();
        assert_ne!(prog, 0);
        let used = tight.memory_used_bytes();
        let longest = "a".repeat(MAX_PROGRAM_IDENTIFIER_BYTES);
        tight.bind_attrib_location(prog, 0, &longest);
        assert_eq!(tight.get_error(), constants::OUT_OF_MEMORY);
        assert!(tight.programs.get(&prog).expect("program").bound_attribs.is_empty());
        assert_eq!(tight.memory_used_bytes(), used, "a refused bind drifted the counter");

        // Negative control: a short name inside the headroom binds and stays inside the cap.
        tight.bind_attrib_location(prog, 0, "a_pos");
        assert_eq!(tight.get_error(), constants::NO_ERROR);
        assert_eq!(tight.programs.get(&prog).expect("program").bound_attribs.len(), 1);
        assert!(tight.memory_used_bytes() <= tight.max_memory_bytes);
        assert_eq!(tight.memory_used_bytes(), scan_memory(&tight));
    }

    #[test]
    fn linking_past_memory_budget_fails_with_out_of_memory() {
        // Linking consumes the shaders' raw IR, so a program only has to be refused when its
        // own tables cost more than the IR they release. A wide uniform block makes that true.
        let src = many_uniform_source(512);
        let vs_src = "precision highp float;\nattribute vec2 a_pos;\n\
                      void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
        let mut roomy = make_context(1, 1, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
        let vs = roomy.create_shader(constants::VERTEX_SHADER);
        roomy.shader_source(vs, vs_src);
        assert!(roomy.compile_shader(vs));
        let fs = roomy.create_shader(constants::FRAGMENT_SHADER);
        roomy.shader_source(fs, &src);
        assert!(roomy.compile_shader(fs));
        let used = roomy.memory_used_bytes();
        let prog = roomy.create_program();
        roomy.attach_shader(prog, vs);
        roomy.attach_shader(prog, fs);
        assert!(roomy.link_program(prog));
        let linked = roomy.memory_used_bytes();
        assert!(linked > used, "the linked program retained nothing");
        // The link releases the raw IR, so only the program's own tables can pass the cap.
        let cap = linked - 1;

        // A budget one byte short of that total refuses the link and keeps the cap.
        let mut tight = make_context(1, 1, GlApi::WebGl1, false, false, cap);
        let vs = tight.create_shader(constants::VERTEX_SHADER);
        tight.shader_source(vs, vs_src);
        assert!(tight.compile_shader(vs));
        let fs = tight.create_shader(constants::FRAGMENT_SHADER);
        tight.shader_source(fs, &src);
        assert!(tight.compile_shader(fs));
        assert_eq!(tight.memory_used_bytes(), used, "the tight context compiled differently");
        let prog = tight.create_program();
        tight.attach_shader(prog, vs);
        tight.attach_shader(prog, fs);
        assert!(!tight.link_program(prog));
        assert_eq!(tight.get_error(), constants::OUT_OF_MEMORY);
        assert!(tight.memory_used_bytes() <= tight.max_memory_bytes);
        assert_eq!(tight.memory_used_bytes(), scan_memory(&tight));

        // Negative control: one byte of headroom links and stays inside the cap.
        let mut fits = make_context(1, 1, GlApi::WebGl1, false, false, cap + 1);
        let vs = fits.create_shader(constants::VERTEX_SHADER);
        fits.shader_source(vs, vs_src);
        assert!(fits.compile_shader(vs));
        let fs = fits.create_shader(constants::FRAGMENT_SHADER);
        fits.shader_source(fs, &src);
        assert!(fits.compile_shader(fs));
        let prog = fits.create_program();
        fits.attach_shader(prog, vs);
        fits.attach_shader(prog, fs);
        assert!(fits.link_program(prog), "log {:?}", fits.get_program_info_log(prog));
        assert_eq!(fits.get_error(), constants::NO_ERROR);
        assert_eq!(fits.memory_used_bytes(), linked);
        assert!(fits.memory_used_bytes() <= fits.max_memory_bytes);
    }

    #[test]
    fn delete_releases_every_tracked_object() {
        let mut ctx = context(GlApi::WebGl1);
        let baseline = ctx.memory_used_bytes();
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 4, 4);
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(
            vs,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        );
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}");
        assert!(ctx.compile_shader(fs));
        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        assert!(ctx.link_program(prog));
        let vao = ctx.create_vertex_array();
        let sampler = ctx.create_sampler();
        assert!(ctx.memory_used_bytes() > baseline);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        ctx.delete_framebuffer(fbo);
        ctx.delete_renderbuffer(rb);
        ctx.delete_program(prog);
        ctx.delete_shader(vs);
        ctx.delete_shader(fs);
        ctx.delete_vertex_array(vao);
        ctx.delete_sampler(sampler);
        ctx.delete_texture(tex);
        assert_eq!(ctx.memory_used_bytes(), baseline);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    #[test]
    fn deferred_delete_shader_still_links_and_reclaims_on_program_delete() {
        let mut ctx = context(GlApi::WebGl1);
        let baseline = ctx.memory_used_bytes();
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, VS);
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, FS);
        assert!(ctx.compile_shader(fs));
        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        // WebGL flags an attached shader for deletion instead of dropping it under the program.
        ctx.delete_shader(vs);
        ctx.delete_shader(fs);
        assert_eq!(ctx.shaders.len(), 2, "a deleted attached shader must survive");
        assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
        assert_eq!(ctx.shaders.len(), 2, "the link dropped a flagged shader");
        // Deleting the last referencing program reaps both flagged shaders.
        ctx.delete_program(prog);
        assert!(ctx.shaders.is_empty(), "flagged shaders leaked");
        assert_eq!(ctx.memory_used_bytes(), baseline, "flagged shaders leaked bytes");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        // Negative control: a shader that was never deleted outlives the program.
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, VS);
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, FS);
        assert!(ctx.compile_shader(fs));
        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        assert!(ctx.link_program(prog));
        ctx.delete_program(prog);
        assert_eq!(ctx.shaders.len(), 2, "an undeleted shader must outlive its program");
        ctx.delete_shader(vs);
        ctx.delete_shader(fs);
        assert_eq!(ctx.memory_used_bytes(), baseline);
    }

    #[test]
    fn deleted_current_program_keeps_drawing_and_reclaims_on_unbind() {
        let mut ctx = context(GlApi::WebGl1);
        covering_triangle(&mut ctx);
        let baseline = ctx.memory_used_bytes();
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform vec4 u_tint;\n\
             void main(){gl_FragColor=u_tint;}",
        );
        ctx.use_program(prog);
        let attached = ctx.programs.get(&prog).expect("program").attached.clone();
        for shader in attached {
            ctx.delete_shader(shader);
        }
        // WebGL keeps a deleted program installed while it is the current one.
        ctx.delete_program(prog);
        assert!(ctx.programs.contains_key(&prog), "the current program was reaped early");
        assert_eq!(ctx.get_parameter(constants::CURRENT_PROGRAM), ParameterValue::Int(prog as i32));

        // Draws, uniforms and state queries still work through the deleted program.
        let tint = ctx.get_uniform_location(prog, "u_tint");
        assert!(tint >= 0, "the deleted program lost its uniform locations");
        ctx.uniform4f(tint, 0.0, 1.0, 0.0, 1.0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255], "the deleted program stopped drawing");

        // Binding it again is allowed; only a bind to a deleted non-current program is an error.
        ctx.use_program(prog);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // Unbinding reaps the program and both shaders that were deleted under it.
        ctx.use_program(0);
        assert!(!ctx.programs.contains_key(&prog), "the deferred program leaked");
        assert!(ctx.shaders.is_empty(), "the deleted shaders leaked");
        assert_eq!(ctx.memory_used_bytes(), baseline, "deferred delete leaked bytes");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        // A deleted program that is not current is reaped immediately.
        let other = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}",
        );
        let shaders = ctx.programs.get(&other).expect("program").attached.clone();
        ctx.delete_program(other);
        assert!(!ctx.programs.contains_key(&other), "a non-current program survived its delete");
        ctx.use_program(other);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        for shader in shaders {
            ctx.delete_shader(shader);
        }
        assert_eq!(ctx.memory_used_bytes(), baseline, "the immediate delete leaked bytes");
    }

    #[test]
    fn relink_after_raw_dropped_recompiles_from_packed_source() {
        let mut ctx = context(GlApi::WebGl1);
        let vs_src = "precision highp float;\nattribute vec2 a_pos;\n\
                      void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
        let fs_src = "precision mediump float;\n\
                      void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}";
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, vs_src);
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, fs_src);
        assert!(ctx.compile_shader(fs));
        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
        // The first link consumed the raw IR instead of cloning it.
        assert!(ctx.shaders.get(&vs).expect("vs").raw.is_none(), "link cloned the vertex IR");
        assert!(ctx.shaders.get(&fs).expect("fs").raw.is_none(), "link cloned the fragment IR");
        let after_first_link = ctx.memory_used_bytes();
        assert!(after_first_link > 0);

        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        let after_first_draw = ctx.memory_used_bytes();

        // A second link re-parses the packed source and keeps the same memory footprint.
        assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
        assert!(ctx.shaders.get(&vs).expect("vs").raw.is_none(), "relink retained vertex IR");
        assert_eq!(ctx.memory_used_bytes(), after_first_draw, "relink changed the footprint");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        ctx.use_program(prog);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255], "relink changed the render");
    }

    #[test]
    fn get_shader_source_roundtrips_packed_source() {
        let mut ctx = context(GlApi::WebGl1);
        let baseline = ctx.memory_used_bytes();
        let shader = ctx.create_shader(constants::FRAGMENT_SHADER);
        let source = realistic_fragment(0);
        assert!(source.len() > 2048, "test source is only {} B", source.len());
        ctx.shader_source(shader, &source);
        assert_eq!(ctx.get_shader_source(shader).as_deref(), Some(source.as_str()));
        let packed = ctx.shaders.get(&shader).expect("shader").source.heap_bytes();
        assert!(packed * 2 < source.len(), "{packed} B retained for {} B", source.len());
        assert!(ctx.memory_used_bytes() - baseline <= packed + size_of::<ShaderObject>());
        // The source survives a compile, which only reads the packed form.
        assert!(ctx.compile_shader(shader));
        assert_eq!(ctx.get_shader_source(shader).as_deref(), Some(source.as_str()));
        assert_eq!(ctx.get_shader_source(0), None, "unknown shader returned a source");
    }

    /// A Three.js-shaped fragment shader: long, indented, and highly repetitive.
    fn realistic_fragment(layer: usize) -> String {
        let mut src = String::from(
            "precision highp float;\nprecision highp int;\n\
             varying vec2 v_uv;\n\
             uniform sampler2D u_diffuse;\nuniform sampler2D u_normal_map;\n\
             uniform vec4 u_tint;\nuniform vec3 u_light_direction;\n\
             uniform vec3 u_light_color;\nuniform float u_roughness;\n\
             uniform float u_metallic;\nuniform mat4 u_shadow_matrix;\n",
        );
        for index in 0..8 {
            src.push_str(&format!("uniform vec4 u_layer_{index};\n"));
        }
        for index in 0..5 {
            src.push_str(&format!(
                "vec3 layer_{index}(vec2 uv) {{\n\
                 \x20   vec4 texel = texture2D(u_diffuse, uv + vec2({index}.0) * 0.001);\n\
                 \x20   vec3 normal = texture2D(u_normal_map, uv).xyz * 2.0 - 1.0;\n\
                 \x20   float ndotl = max(dot(normalize(normal), u_light_direction), 0.0);\n\
                 \x20   vec3 half_vec = normalize(u_light_direction + vec3(0.0, 0.0, 1.0));\n\
                 \x20   float spec = pow(max(dot(normalize(normal), half_vec), 0.0), 32.0);\n\
                 \x20   return texel.rgb * ndotl * u_light_color + spec * u_roughness;\n\
                 }}\n"
            ));
        }
        src.push_str(
            "void main() {\n    vec2 uv = v_uv;\n    vec3 color = vec3(0.0);\n",
        );
        for index in 0..5 {
            src.push_str(&format!("    color += layer_{index}(uv) * u_layer_{index}.rgb;\n"));
        }
        src.push_str(&format!(
            "    color *= u_tint.rgb * {layer}.0;\n    gl_FragColor = vec4(color, 1.0);\n}}\n"
        ));
        src
    }

    #[test]
    fn shader_memory_compaction_budget() {
        let mut ctx = context(GlApi::WebGl1);
        let baseline = ctx.memory_used_bytes();
        let mut programs = Vec::new();
        let mut source_bytes = 0usize;
        for layer in 0..20 {
            let source = realistic_fragment(layer);
            source_bytes += source.len();
            programs.push(link(&mut ctx, VS, &source));
        }
        let linked = ctx.memory_used_bytes() - baseline;
        let per_program = linked / programs.len();
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        assert!(
            per_program < 8192,
            "{per_program} B retained per linked program from {} B of GLSL",
            source_bytes / programs.len()
        );

        // Flagging every shader for deletion keeps its bytes while a program still attaches it.
        let mut shaders = Vec::new();
        for &prog in &programs {
            let attached = ctx.programs.get(&prog).expect("program").attached.clone();
            for shader in attached {
                ctx.delete_shader(shader);
                shaders.push(shader);
            }
        }
        assert_eq!(ctx.shaders.len(), shaders.len(), "flagged shaders were reaped early");
        assert_eq!(ctx.memory_used_bytes() - baseline, linked, "flagging changed the footprint");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        // Deleting the programs reaps every flagged shader and returns to the baseline.
        for prog in programs {
            ctx.delete_program(prog);
        }
        assert!(ctx.shaders.is_empty(), "flagged shaders leaked");
        assert_eq!(ctx.memory_used_bytes(), baseline, "cleanup leaked bytes");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    #[test]
    fn shader_and_program_objects_stay_compact() {
        // wasm32: 44 B for a shader and a single-pointer hash bucket for a boxed program.
        let shader_budget = if size_of::<usize>() == 4 { 48 } else { 80 };
        assert!(
            size_of::<ShaderObject>() <= shader_budget,
            "ShaderObject grew to {} B",
            size_of::<ShaderObject>()
        );
        assert!(
            size_of::<(u32, Box<ProgramObject>)>() <= 2 * size_of::<usize>(),
            "a program hash bucket grew to {} B",
            size_of::<(u32, Box<ProgramObject>)>()
        );
        assert!(size_of::<ProgramObject>() > size_of::<(u32, Box<ProgramObject>)>());
    }

    #[test]
    fn clear_bufferfv_keeps_an_alpha_false_drawing_buffer_opaque() {
        let mut ctx = make_context(4, 4, GlApi::WebGl2, false, false, DEFAULT_MAX_MEMORY_BYTES);
        // The WebGL 2 shape: `drawbuffer` is a draw-buffer slot, not an attachment enum.
        ctx.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 0.25]);
        assert_eq!(ctx.framebuffer_rgba8()[3], 255, "zero-copy plane kept the requested alpha");
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);

        // Negative controls: `alpha: true` keeps 0.25, and an FBO keeps it in both modes.
        let mut alpha = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
        alpha.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 0.25]);
        assert_eq!(alpha.framebuffer_rgba8()[3], 64);
        assert_eq!(alpha.read_pixels(0, 0, 1, 1)[3], 64);

        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.clear_bufferfv(constants::COLOR, 0, &[0.0, 1.0, 0.0, 0.25]);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 255, 0, 64]);
    }

    #[test]
    fn resize_keeps_an_alpha_false_drawing_buffer_opaque() {
        let mut ctx = make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(ctx.framebuffer_rgba8()[3], 255);
        ctx.resize(8, 8).expect("resize");
        let plane = ctx.framebuffer_rgba8();
        assert_eq!(plane.len(), 8 * 8 * 4);
        assert!(
            plane.iter().skip(3).step_by(4).all(|a| *a == 255),
            "the reallocated plane is transparent until the next clear"
        );
        assert_eq!(ctx.read_pixels(7, 7, 1, 1)[3], 255);

        // Negative control: `alpha: true` keeps the freshly zeroed plane transparent.
        let mut alpha = make_context(4, 4, GlApi::WebGl1, false, true, DEFAULT_MAX_MEMORY_BYTES);
        alpha.clear_color(0.0, 0.0, 0.0, 1.0);
        alpha.clear(constants::COLOR_BUFFER_BIT);
        alpha.resize(8, 8).expect("resize");
        assert_eq!(alpha.framebuffer_rgba8()[3], 0);
        assert_eq!(alpha.read_pixels(7, 7, 1, 1)[3], 0);
    }

    #[test]
    fn renderbuffer_restorage_resizes_the_attached_framebuffer() {
        let mut ctx = context(GlApi::WebGl1);
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 4, 4);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::RENDERBUFFER,
            rb,
        );
        // Re-specify the storage while it is attached: the FBO must follow the new size.
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 8, 8);
        assert_eq!(ctx.framebuffers.get(&fbo).expect("fbo").target.width, 8);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 1.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(&ctx.read_pixels(0, 0, 4, 4)[0..4], &[0, 255, 0, 255]);
        assert_eq!(&ctx.read_pixels(4, 4, 1, 1)[0..4], &[0, 255, 0, 255], "grown region");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // A depth-only FBO follows its renderbuffer too.
        let depth = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
        let depth_fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, depth_fbo);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::RENDERBUFFER,
            depth,
        );
        ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 8, 8);
        let target = &ctx.framebuffers.get(&depth_fbo).expect("fbo").target;
        assert_eq!((target.width, target.height), (8, 8));
        assert_eq!(target.depth.as_ref().expect("depth").len(), 8 * 8);

        // Negative control: re-storing an unattached renderbuffer leaves this FBO alone.
        let spare = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, spare);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 16, 16);
        assert_eq!(ctx.framebuffers.get(&fbo).expect("fbo").target.width, 8);
        assert_eq!(ctx.framebuffers.get(&depth_fbo).expect("fbo").target.width, 8);
    }

    #[test]
    fn renderbuffer_restorage_keeps_unsynced_color_texture_draws() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::RENDERBUFFER,
            rb,
        );
        ctx.viewport(0, 0, 4, 4);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);

        // The red clear lives in the plane only; re-specifying the depth renderbuffer must
        // flush it to the colour texture before the FBO is rebuilt from its attachments.
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let (width, height, pixels) = ctx
            .textures
            .get(&tex)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("colour texture");
        assert_eq!((width, height), (4, 4));
        assert_eq!(&pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[pixels.len() - 4..], &[255, 0, 0, 255]);
        assert_eq!(ctx.read_pixels(0, 0, 4, 4), [255, 0, 0, 255].repeat(16));

        // Negative control: re-storing an unattached renderbuffer leaves the texture alone.
        let spare = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, spare);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 8, 8);
        let (_, _, after) = ctx
            .textures
            .get(&tex)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("colour texture");
        assert_eq!(&after[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn level_only_texture_attachment_uses_the_level_dims_without_counter_drift() {
        let mut ctx = context(GlApi::WebGl2);
        let baseline = ctx.memory_used_bytes();
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        // Level 1 is the only level ever defined, so `base_dims()` stays (0, 0).
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            1,
            constants::RGBA8,
            31,
            31,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.textures.get(&tex).expect("texture").base_dims(), (0, 0));
        let uploaded = ctx.memory_used_bytes();
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            1,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        let target = &ctx.framebuffers.get(&fbo).expect("fbo").target;
        assert_eq!((target.width, target.height), (31, 31), "level 1 dims, not base >> level");
        assert_eq!(
            ctx.memory_used_bytes(),
            uploaded + size_of::<FramebufferObject>() + 31 * 31 * 4
        );
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        ctx.viewport(0, 0, 31, 31);
        ctx.clear_color(0.0, 0.0, 1.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let pixels = ctx.read_pixels(0, 0, 31, 31);
        assert_eq!(pixels.len(), 31 * 31 * 4);
        assert!(
            pixels.chunks_exact(4).all(|pixel| pixel == [0, 0, 255, 255]),
            "every one of the 961 pixels must be cleared"
        );
        // The writeback replaced level 1 at its own size, so the counter did not move.
        assert_eq!(
            ctx.memory_used_bytes(),
            uploaded + size_of::<FramebufferObject>() + 31 * 31 * 4,
            "writeback drifted"
        );
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.delete_framebuffer(fbo);
        ctx.delete_texture(tex);
        assert_eq!(ctx.memory_used_bytes(), baseline, "counter did not return to baseline");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    #[test]
    fn compile_logs_are_capped_and_never_pass_the_budget() {
        let budget = 1024 * 1024;
        let mut ctx = make_context(4, 4, GlApi::WebGl1, false, false, budget);
        let baseline = ctx.memory_used_bytes();

        // `#error` embeds the rest of the line, so one error log can be as large as the source.
        // The two-byte run also puts the 8 KiB cap inside a character, so it must walk back.
        let shader = ctx.create_shader(constants::FRAGMENT_SHADER);
        let mut src = String::from("precision mediump float;\n#error ");
        src.push_str(&"é".repeat(400_000));
        src.push('\n');
        ctx.shader_source(shader, &src);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert!(!ctx.compile_shader(shader));
        assert!(ctx.memory_used_bytes() <= budget, "counter passed the cap");
        let log = ctx.get_shader_info_log(shader).len();
        assert!(log > 0 && log <= MAX_INFO_LOG_BYTES, "log {log} bytes");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        ctx.delete_shader(shader);
        assert_eq!(ctx.memory_used_bytes(), baseline, "the capped log leaked");

        // A compile refused for memory keeps no unpriced log, even with no headroom at all.
        let shader = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(
            shader,
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}\n",
        );
        let charged = ctx.memory_used_bytes();
        let filler = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, filler);
        ctx.buffer_data(
            constants::ARRAY_BUFFER,
            &vec![0u8; budget - charged - size_of::<BufferObject>() - 8],
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert!(!ctx.compile_shader(shader));
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert!(ctx.memory_used_bytes() <= budget, "counter passed the cap");
        assert!(ctx.get_shader_info_log(shader).is_empty(), "the OOM path retained a log");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        ctx.delete_shader(shader);
        ctx.delete_buffer(filler);
        assert_eq!(ctx.memory_used_bytes(), baseline, "0 B leak");
    }

    fn many_uniform_source(count: usize) -> String {
        let mut src = String::from("precision highp float;\n");
        for index in 0..count {
            src.push_str(&format!("uniform float u{index};\n"));
        }
        src.push_str("void main(){gl_FragColor=vec4(u0);}\n");
        src
    }

    #[test]
    fn compile_shader_charges_reflection_and_rejects_past_the_budget() {
        let count = 512usize;
        let src = many_uniform_source(count);
        let mut roomy = make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
        let baseline = roomy.memory_used_bytes();
        let shader = roomy.create_shader(constants::FRAGMENT_SHADER);
        roomy.shader_source(shader, &src);
        assert!(roomy.compile_shader(shader), "log: {}", roomy.get_shader_info_log(shader));
        let charge = roomy.memory_used_bytes() - baseline;
        // The reflection descriptors are charged on top of the packed source, not just the ops.
        let packed = roomy.shaders.get(&shader).expect("shader").source.heap_bytes();
        assert!(
            charge >= packed + count * size_of::<UniformDesc>(),
            "charge {charge} does not cover {packed} bytes of source and {count} uniforms"
        );
        assert_eq!(roomy.memory_used_bytes(), scan_memory(&roomy));

        // A budget one byte short of that charge rejects the compile and keeps no raw IR.
        let mut tight =
            make_context(4, 4, GlApi::WebGl1, false, false, baseline + charge - 1);
        let shader = tight.create_shader(constants::FRAGMENT_SHADER);
        tight.shader_source(shader, &src);
        assert_eq!(tight.get_error(), constants::NO_ERROR);
        assert!(!tight.compile_shader(shader));
        assert_eq!(tight.get_error(), constants::OUT_OF_MEMORY);
        assert!(!tight.get_shader_compiled(shader));
        assert!(tight.shaders.get(&shader).expect("shader").raw.is_none(), "raw IR retained");
        assert!(!tight.get_shader_info_log(shader).is_empty(), "missing error log");
        assert!(tight.memory_used_bytes() <= tight.max_memory_bytes);
        assert_eq!(tight.memory_used_bytes(), scan_memory(&tight));

        // Negative control: the same source one byte over the charge compiles.
        let mut fits = make_context(4, 4, GlApi::WebGl1, false, false, baseline + charge);
        let shader = fits.create_shader(constants::FRAGMENT_SHADER);
        fits.shader_source(shader, &src);
        assert!(fits.compile_shader(shader));
        assert_eq!(fits.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn rejected_draw_releases_rasterizer_scratch_and_keeps_the_cap() {
        let budget = 5 * 1024 * 1024;
        let mut ctx = make_context(1024, 1024, GlApi::WebGl1, false, true, budget);
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let corners = [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0)];
        let count = 10_500usize;
        let mut verts = Vec::new();
        for index in 0..count {
            let (x, y) = corners[index % 3];
            verts.extend_from_slice(&x.to_le_bytes());
            verts.extend_from_slice(&y.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.use_program(prog);
        ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, count as i32);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        // The rejected draw's scratch was dropped, which only a replaced `Rasterizer` can show.
        assert!(!ctx.rasterizer.last_draw_oom(), "rejected draw kept its scratch");
        // The scratch was released, so the same oversized draw is still rejected rather than
        // accepted against the unlimited cap a bare `Rasterizer::new()` would leave behind.
        ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, count as i32);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        // A small draw after the release still renders.
        ctx.viewport(0, 0, 4, 4);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![255, 0, 0, 255]);
    }

    /// Builds a 64x64 context whose budget is below one large draw's whole clip transient.
    fn chunked_draw_context(budget: usize) -> GlContext {
        GlContext::new(ContextConfig {
            width: 64,
            height: 64,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: budget,
        })
        .expect("context")
    }

    /// Appends `(x, y)` vertex data for `points`.
    fn push_xy(verts: &mut Vec<u8>, points: &[(f32, f32)]) {
        for &(x, y) in points {
            verts.extend_from_slice(&x.to_le_bytes());
            verts.extend_from_slice(&y.to_le_bytes());
        }
    }

    /// Asserts two RGBA8 readbacks match, naming the first differing pixel.
    fn assert_pixels_eq(actual: &[u8], expected: &[u8], context: &str) {
        if actual.len() != expected.len() {
            panic!("{context}: readback lengths differ");
        }
        let diff = actual
            .chunks_exact(4)
            .zip(expected.chunks_exact(4))
            .position(|(a, b)| a != b);
        if let Some(pixel) = diff {
            panic!(
                "{context}: pixel {pixel} differs: {:?} != {:?}",
                &actual[pixel * 4..pixel * 4 + 4],
                &expected[pixel * 4..pixel * 4 + 4]
            );
        }
    }

    #[test]
    fn streams_huge_draws_in_chunks_without_out_of_memory() {
        let mut ctx = chunked_draw_context(8 * 1024 * 1024);
        let budget = ctx.max_memory_bytes;
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             varying vec2 v_pos;\nvoid main(){v_pos=a_pos;\
             gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_pos;\n\
             void main(){gl_FragColor=vec4(v_pos*0.5+0.5,0.25,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let zero_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, zero_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 8]);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(1);
        ctx.vertex_attrib_divisor(1, 1);

        // 20,000 triangles: 100 overlapping bands of 100 triangles across the 64x64 target.
        let mut verts = Vec::new();
        for tri in 0..20_000u32 {
            let y0 = -1.0 + 2.0 * (tri / 100) as f32 / 200.0;
            let x0 = -1.0 + 2.0 * (tri % 100) as f32 / 100.0;
            push_xy(&mut verts, &[(x0, y0), (x0 + 0.04, y0), (x0, y0 + 0.02)]);
        }
        let vertices = verts.len() / 8;
        assert_eq!(vertices, 60_000);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        let mut index_bytes = Vec::new();
        for index in 0..vertices as u32 {
            index_bytes.extend_from_slice(&index.to_le_bytes());
        }
        let index_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
        // Every buffer is staged, so a chunk-sized budget below can force the boundaries
        // without also refusing the uploads it prices against the same cap.
        ctx.max_memory_bytes = 46_000 * GlContext::clip_bytes_per_vert(2);
        let chunk = ctx.draw_chunk_verts();
        assert_eq!(chunk, 46_000);
        assert!(vertices > chunk, "the whole draw fits one chunk, so chunking is untested");
        assert!(vertices * size_of::<ClipVertex>() > budget);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, vertices as i32);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let chunked = ctx.read_pixels(0, 0, 64, 64);
        assert!(chunked.chunks_exact(4).any(|pixel| pixel[2] > 0), "nothing rendered");

        // The same triangles in manual 3,000-triangle slices: chunk boundaries must not show.
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let mut first = 0;
        while first < vertices {
            let len = (vertices - first).min(9_000);
            ctx.draw_arrays(constants::TRIANGLES, first as i32, len as i32);
            first += len;
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_pixels_eq(
            &ctx.read_pixels(0, 0, 64, 64),
            &chunked,
            "draw_arrays chunking changed pixels",
        );

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, vertices as i32, constants::UNSIGNED_INT, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_pixels_eq(
            &ctx.read_pixels(0, 0, 64, 64),
            &chunked,
            "draw_elements chunking changed pixels",
        );

        ctx.clear(constants::COLOR_BUFFER_BIT);
        let mut first = 0;
        while first < vertices {
            let len = (vertices - first).min(9_000);
            ctx.draw_elements(constants::TRIANGLES, len as i32, constants::UNSIGNED_INT, first * 4);
            first += len;
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_pixels_eq(
            &ctx.read_pixels(0, 0, 64, 64),
            &chunked,
            "draw_elements slices changed pixels",
        );

        // A 12-vertex, 36-index mesh instanced past one batch boundary, so the second
        // instance group starts a fresh raster pass.
        let mut mesh = Vec::new();
        for row in 0..=2u32 {
            for col in 0..=3u32 {
                let x = col as f32 / 3.0 * 0.05 - 0.025;
                let y = row as f32 / 2.0 * 0.05 - 0.025;
                push_xy(&mut mesh, &[(x, y)]);
            }
        }
        let mut mesh_indices = Vec::new();
        for row in 0..2u32 {
            for col in 0..3u32 {
                let base = (row * 4 + col) as u16;
                for index in [base, base + 1, base + 4, base + 1, base + 5, base + 4] {
                    mesh_indices.extend_from_slice(&index.to_le_bytes());
                }
            }
        }
        assert_eq!(mesh_indices.len() / 2, 36);
        let instances = (ctx.instanced_batch_verts() / 36 + 8) as u32;
        assert!(
            (instances * 36) as usize > ctx.instanced_batch_verts(),
            "the instances must cross one batch boundary"
        );
        assert!(
            (instances * 36) as usize * size_of::<ClipVertex>() > budget,
            "the instanced transient fits the budget, so this does not exercise chunking"
        );
        let mesh_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, mesh_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &mesh);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        let mut offsets = Vec::new();
        for instance in 0..instances {
            let x = (instance % 61) as f32 * 2.0 / 61.0 - 1.0;
            let y = (instance / 61) as f32 * 2.0 / 61.0 - 1.0;
            push_xy(&mut offsets, &[(x, y)]);
        }
        let offset_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, offset_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &offsets);
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
        let mesh_index_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, mesh_index_buffer);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &mesh_indices);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements_instanced(
            constants::TRIANGLES,
            36,
            constants::UNSIGNED_SHORT,
            0,
            instances as i32,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let instanced = ctx.read_pixels(0, 0, 64, 64);
        assert!(instanced.chunks_exact(4).any(|pixel| pixel[2] > 0), "no instance rendered");

        ctx.clear(constants::COLOR_BUFFER_BIT);
        for instance in 0..instances as usize {
            ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, instance * 8);
            ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 1);
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_pixels_eq(
            &ctx.read_pixels(0, 0, 64, 64),
            &instanced,
            "instanced chunking changed pixels",
        );
    }

    #[test]
    fn chunked_triangle_strip_keeps_winding_across_the_boundary() {
        let mut ctx = chunked_draw_context(4 * 1024 * 1024);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        // Culling turns a parity slip at a chunk boundary into whole missing triangles.
        ctx.enable(constants::CULL_FACE);
        ctx.cull_face(constants::BACK);
        ctx.front_face(constants::CW);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let strip = 20_000usize;
        // The first chunk zigzags across the lower half; the upper half only the second
        // chunk reaches, so a parity slip there leaves it unpainted.
        let split = 17_000usize;
        let mut points = Vec::new();
        for index in 0..strip {
            let x = -1.0 + 2.0 * (index % 200) as f32 / 200.0;
            let upper = index >= split;
            let low = if upper { 0.35 } else { -0.95 };
            let y = if index % 2 == 0 { low } else { low + 0.6 };
            points.push((x, y));
        }
        let mut verts = Vec::new();
        push_xy(&mut verts, &points);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        // The same triangles emitted explicitly: winding must not depend on chunking.
        let mut triangles = Vec::new();
        for i in 0..strip - 2 {
            let (a, b, c) = if i % 2 == 0 { (i, i + 1, i + 2) } else { (i + 1, i, i + 2) };
            push_xy(&mut triangles, &[points[a], points[b], points[c]]);
        }
        let tri_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, tri_buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &triangles);
        // Both buffers are staged, so a chunk-sized budget below can force the boundary
        // without also refusing the uploads it would price against the same cap.
        ctx.max_memory_bytes = 10_000 * GlContext::clip_bytes_per_vert(0);
        let chunk = ctx.draw_chunk_verts();
        assert_eq!(chunk, 10_000);
        assert!(chunk < strip, "the strip must cross one chunk boundary");

        // Attribute 0 records the buffer bound at the pointer call, so rebind the strip's.
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, strip as i32);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let chunked = ctx.read_pixels(0, 0, 64, 64);
        assert!(chunked.chunks_exact(4).any(|pixel| pixel[0] > 200), "the strip rendered nothing");
        let top_red = chunked[..64 * 8 * 4].chunks_exact(4).any(|pixel| pixel[0] > 200);
        let bottom_red = chunked[64 * 56 * 4..].chunks_exact(4).any(|pixel| pixel[0] > 200);
        assert!(top_red && bottom_red, "a chunk boundary left one half of the strip unpainted");

        // The same triangles emitted explicitly: winding must not depend on chunking.
        ctx.bind_buffer(constants::ARRAY_BUFFER, tri_buffer);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, (strip as i32 - 2) * 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_pixels_eq(
            &ctx.read_pixels(0, 0, 64, 64),
            &chunked,
            "strip chunking changed winding",
        );
    }

    /// The chunk and the instanced batch are priced from the bound program's compact clip
    /// stride, so a fixed `ClipVertex` no longer splits a draw into 19 passes.
    #[test]
    fn compact_stride_sizes_the_draw_chunk_and_the_instanced_batch() {
        let mut ctx = chunked_draw_context(DEFAULT_MAX_MEMORY_BYTES);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_a;\n\
             void main(){v_a=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_a;\n\
             void main(){gl_FragColor=vec4(v_a,0.0,1.0);}",
        );
        ctx.use_program(prog);
        // 5 header floats plus one float per varying slot, never the 276-byte `ClipVertex`.
        assert_eq!(GlContext::clip_bytes_per_vert(0), 20);
        assert_eq!(GlContext::clip_bytes_per_vert(2), 28);
        assert_eq!(GlContext::clip_bytes_per_vert(8), 52);
        assert!(size_of::<ClipVertex>() > 9 * GlContext::clip_bytes_per_vert(2));
        // 4 MiB of 28-byte vertices is 149,796, past the vertex cap the cache tolerates.
        assert_eq!(ctx.draw_chunk_verts(), MAX_DRAW_CHUNK_VERTS);
        // The 5 MiB instanced transient binds the same way.
        assert_eq!(ctx.instanced_batch_verts(), MAX_DRAW_CHUNK_VERTS);
        // A budget under both caps scales the chunk and the batch with it.
        ctx.max_memory_bytes = 46_000 * GlContext::clip_bytes_per_vert(2);
        assert_eq!(ctx.draw_chunk_verts(), 46_000);
        assert_eq!(ctx.instanced_batch_verts(), 46_000);
    }

    /// Throughput probe for the shape the compact chunking targets: 100k triangles through a
    /// `dFdx`/`dFdy` normal-map shader with additive `SRC_ALPHA`/`ONE` blending, exact quality.
    /// Ignored by default because it is a timing run.
    #[test]
    #[ignore = "throughput measurement; run with --ignored --nocapture"]
    fn chunked_100k_triangle_frame_throughput() {
        use std::time::Instant;
        let mut ctx = chunked_draw_context(DEFAULT_MAX_MEMORY_BYTES);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec3 a_pos;\nattribute vec3 a_nrm;\n\
             varying vec3 v_nrm;\nvarying vec3 v_pos;\n\
             void main(){v_nrm=a_nrm;v_pos=a_pos;gl_Position=vec4(a_pos,1.0);}",
            "precision highp float;\nvarying vec3 v_nrm;\nvarying vec3 v_pos;\n\
             void main(){\n\
               vec3 d = dFdx(v_pos) + dFdy(v_pos);\n\
               vec3 n = normalize(v_nrm + d);\n\
               gl_FragColor = vec4(n * 0.5 + 0.5, 0.5);\n\
             }",
        );
        ctx.use_program(prog);
        ctx.enable(constants::BLEND);
        ctx.blend_func(constants::SRC_ALPHA, constants::ONE);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        // 100k triangles over the 64x64 target, three attributes interleaved per vertex.
        let triangles = 100_000u32;
        let mut verts = Vec::with_capacity(triangles as usize * 3 * 24);
        let mut push = |x: f32, y: f32, z: f32, n: [f32; 3]| {
            for value in [x, y, z, n[0], n[1], n[2]] {
                verts.extend_from_slice(&value.to_le_bytes());
            }
        };
        for tri in 0..triangles {
            let x = -1.0 + 2.0 * (tri % 200) as f32 / 200.0;
            let y = -1.0 + 2.0 * (tri / 200 % 200) as f32 / 200.0;
            push(x, y, 0.0, [0.0, 0.0, 1.0]);
            push(x + 0.01, y, 0.0, [0.0, 0.0, 1.0]);
            push(x, y + 0.01, 0.0, [0.0, 0.0, 1.0]);
        }
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
        ctx.enable_vertex_attrib_array(1);
        let vertices = (triangles * 3) as i32;
        let frame = |ctx: &mut GlContext| {
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.draw_arrays(constants::TRIANGLES, 0, vertices);
        };        for _ in 0..2 {
            frame(&mut ctx);
        }
        let before = ctx.rasterizer.raster_passes;
        let start = Instant::now();
        for _ in 0..5 {
            frame(&mut ctx);
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000.0 / 5.0;
        let passes = (ctx.rasterizer.raster_passes - before) / 5;
        println!(
            "100k-tri dFdx + SrcAlphaOne at 64x64: chunk {} verts, {passes} raster passes/frame, \
             {elapsed:.2} ms/frame",
            ctx.draw_chunk_verts()
        );
    }

    #[test]
    fn end_frame_leaves_no_pending_work() {
        let mut ctx = context(GlApi::WebGl1);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert!(ctx.take_dirty());
        ctx.end_frame();
        assert!(!ctx.take_dirty(), "end_frame re-dirtied an already-presented buffer");
        // A draw after the present re-arms the gate.
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert!(ctx.take_dirty());

        // Negative control: a preserved buffer is not cleared, so it stays presented.
        let mut keep = GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: true,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        keep.clear_color(1.0, 0.0, 0.0, 1.0);
        keep.clear(constants::COLOR_BUFFER_BIT);
        assert!(keep.take_dirty());
        keep.end_frame();
        assert!(!keep.take_dirty());
        assert_eq!(&keep.framebuffer_rgba8()[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn every_advertised_max_pname_is_answered() {
        let mut ctx = context(GlApi::WebGl2);
        for (pname, expected) in [
            (constants::MAX_VERTEX_ATTRIBS, 16),
            (constants::MAX_VERTEX_UNIFORM_VECTORS, 256),
            (constants::MAX_FRAGMENT_UNIFORM_VECTORS, 224),
            (constants::MAX_VARYING_VECTORS, 16),
            (constants::MAX_TEXTURE_IMAGE_UNITS, 16),
            (constants::MAX_VERTEX_TEXTURE_IMAGE_UNITS, 16),
            (constants::MAX_COMBINED_TEXTURE_IMAGE_UNITS, 16),
            (constants::MAX_DRAW_BUFFERS, 4),
            (constants::MAX_COLOR_ATTACHMENTS, 4),
            (constants::MAX_UNIFORM_BUFFER_BINDINGS, 16),
        ] {
            assert_eq!(
                ctx.get_parameter(pname),
                ParameterValue::Int(expected),
                "pname 0x{pname:04X}"
            );
            assert_eq!(ctx.get_error(), constants::NO_ERROR, "pname 0x{pname:04X}");
        }
        // An unknown pname is `INVALID_ENUM` and never invents a value.
        assert_eq!(ctx.get_parameter(0x1234_5678), ParameterValue::Unsupported);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    }

    #[test]
    fn shader_precision_format_answers_float_and_int_limits() {
        let mut ctx = context(GlApi::WebGl2);
        for precision in [constants::LOW_FLOAT, constants::MEDIUM_FLOAT, constants::HIGH_FLOAT] {
            assert_eq!(
                ctx.get_shader_precision_format(constants::FRAGMENT_SHADER, precision),
                Some((127, 127, 23))
            );
            assert_eq!(
                ctx.get_shader_precision_format(constants::VERTEX_SHADER, precision),
                Some((127, 127, 23))
            );
        }
        for precision in [constants::LOW_INT, constants::MEDIUM_INT, constants::HIGH_INT] {
            assert_eq!(
                ctx.get_shader_precision_format(constants::FRAGMENT_SHADER, precision),
                Some((31, 30, 0))
            );
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        // Negative controls: an unknown precision or shader type is `INVALID_ENUM`.
        assert_eq!(ctx.get_shader_precision_format(constants::VERTEX_SHADER, 0x1234), None);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        assert_eq!(
            ctx.get_shader_precision_format(constants::TEXTURE_2D, constants::HIGH_FLOAT),
            None
        );
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    }

    #[test]
    fn supported_extensions_and_context_loss_are_stable() {
        let webgl1 = context(GlApi::WebGl1);
        assert!(!webgl1.is_context_lost());
        let extensions = webgl1.get_supported_extensions();
        for name in [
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
        ] {
            assert!(extensions.contains(&name), "missing {name}");
        }
        // WebGL 2 core includes the WebGL 1 list, so only the float-render and loss extensions
        // remain, plus linear filtering for float textures.
        let webgl2 = context(GlApi::WebGl2);
        assert_eq!(
            webgl2.get_supported_extensions(),
            &[
                "EXT_color_buffer_float",
                "EXT_color_buffer_half_float",
                "OES_texture_float_linear",
                "WEBGL_lose_context",
            ]
        );
        assert!(!webgl2.is_context_lost());
    }

    #[test]
    fn tex_image_2d_above_level_zero_keeps_the_counter_exact() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            2,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert!(ctx.textures.get(&tex).expect("texture").mip_count() >= 3);
        // Whatever the allocator materializes for the missing lower levels, the counter is exact.
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    #[test]
    fn tex_sub_image_2d_charges_the_packed_level_promotion() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let baseline = ctx.memory_used_bytes();
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::R8,
            512,
            512,
            constants::RED,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let uploaded = ctx.memory_used_bytes();
        // A 512x512 R8 level is packed to one byte per texel: 256 KiB.
        assert_eq!(uploaded - baseline, 512 * 512);
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            1,
            1,
            constants::RED,
            constants::UNSIGNED_BYTE,
            &[200],
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        // The partial write expands the level to RGBA8, so the counter charges 4 B/texel.
        assert_eq!(ctx.memory_used_bytes() - uploaded, 512 * 512 * 3);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        // Negative control: an already-expanded RGBA8 level has no promotion delta.
        let rgba = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, rgba);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            512,
            512,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let before = ctx.memory_used_bytes();
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &[1, 2, 3, 255],
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(
            ctx.memory_used_bytes(),
            before,
            "an RGBA8 partial write must not move the counter"
        );
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    #[test]
    fn tex_sub_image_2d_refuses_a_promotion_over_the_budget() {
        let budget = 512 * 1024;
        let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, budget);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::R8,
            512,
            512,
            constants::RED,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let packed = ctx.memory_used_bytes();
        assert!(packed <= budget, "the packed upload fits");
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            1,
            1,
            constants::RED,
            constants::UNSIGNED_BYTE,
            &[200],
        );
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert_eq!(ctx.memory_used_bytes(), packed, "a refused promotion must not charge");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
        // The level keeps its packed one-byte storage, so the write left it untouched.
        let texture = ctx.textures.get(&tex).expect("texture");
        assert_eq!(texture.level_bytes(0, 0), 512 * 512);
    }

    /// `setup_state_stable` must be decided on the wide op stream, before `compact_for_program`
    /// empties it into `fast_ops`, or a program whose draw ops rewrite a uniform register looks
    /// stable and the second draw reuses its stale setup.
    #[test]
    fn unstable_setup_reruns_init_draw_on_every_draw() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nuniform float u_n;\n\
             varying vec4 v;\nvoid main(){float n=u_n;n=n+1.0;\
             v=vec4(n*0.25,0.0,0.0,1.0);gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvarying vec4 v;\nvoid main(){gl_FragColor=v;}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        let n = ctx.get_uniform_location(prog, "u_n");
        assert!(n >= 0);
        ctx.uniform1f(n, 1.0);
        let program = ctx.programs.get(&prog).expect("program");
        assert!(!program.vs_setup_stable, "the draw stream rewrites a uniform register");
        let compiled = program.compiled.as_ref().expect("compiled");
        assert!(compiled.vs.ops.is_empty(), "link must fold the wide stream into fast_ops");
        assert!(compiled.vs.fast_ops.is_some(), "link must fold the wide stream into fast_ops");
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let first = center_pixel(&mut ctx);
        assert_eq!(first[1..], [0, 0, 255], "n = 2.0 leaves only the red channel");
        assert!(first[0] > 0, "n = 2.0 must reach the varying");
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(
            center_pixel(&mut ctx),
            first,
            "draw two must re-run init_draw instead of reusing stale setup"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn red_and_r32f_uploads_expand_alpha_to_one() {
        let mut ctx = context(GlApi::WebGl2);
        let r8 = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, r8);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::R8,
            1,
            1,
            constants::RED,
            constants::UNSIGNED_BYTE,
            Some(&[128]),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let (_, _, bytes) = ctx.textures.get(&r8).unwrap().copy_rgba8(0, 0).unwrap();
        assert_eq!(bytes, vec![128, 0, 0, 255], "RED expands alpha to one");

        let r32f = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, r32f);
        let value = 0.5f32.to_le_bytes();
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::R32F,
            1,
            1,
            constants::RED,
            constants::FLOAT,
            Some(&value),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let (_, _, bytes) = ctx.textures.get(&r32f).unwrap().copy_rgba8(0, 0).unwrap();
        assert_eq!(bytes[0], 128);
        assert_eq!(bytes[3], 255, "R32F expands alpha to one");
    }

    #[test]
    fn srgb8_alpha8_texture_attaches_to_a_framebuffer() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::SRGB8_ALPHA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[64, 128, 192, 255, 64, 128, 192, 255, 64, 128, 192, 255, 64, 128, 192, 255]),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        let attachment = ctx.framebuffers.get(&fbo).unwrap().colors[0].unwrap();
        assert_eq!(
            ctx.attachment_color_format(&attachment),
            ColorFormat::Srgb8Alpha8,
            "an sRGB texture keeps its sRGB color format in the FBO"
        );
        ctx.clear_color(0.5, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn tex_2d_array_layers_attach_through_framebuffer_texture_layer() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
        ctx.tex_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            constants::RGBA8,
            2,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.textures.get(&tex).unwrap().level_depth(0, 0), 2);

        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_layer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            tex,
            0,
            1,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        // Unbinding leaves the shadow plane pending until a sync or sample uploads it.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);

        let mut layer = vec![0u8; 2 * 2 * 4];
        assert!(ctx.textures.get(&tex).unwrap().copy_layer_rgba8_flipped(0, 1, &mut layer));
        assert_eq!(&layer[0..4], &[255, 0, 0, 255], "layer 1 receives the clear");
        let mut layer0 = vec![0u8; 2 * 2 * 4];
        assert!(ctx.textures.get(&tex).unwrap().copy_layer_rgba8_flipped(0, 0, &mut layer0));
        assert_eq!(&layer0[0..4], &[0, 0, 0, 0], "layer 0 stays untouched");

        // An out-of-range layer is INVALID_VALUE.
        let other = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, other);
        ctx.framebuffer_texture_layer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            tex,
            0,
            2,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn tex_3d_uploads_and_samples_the_first_slice() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, tex);
        let texels = [255u8, 0, 0, 255, 0, 255, 0, 255];
        ctx.tex_image_3d(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            1,
            1,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&texels),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&tex).unwrap();
        assert_eq!(texture.level_depth(0, 0), 2);

        // Slice 0 is the red texel; a 2D lookup at (0.5, 0.5) samples that first image.
        let mut state = texture.sampler;
        state.min_filter = FilterMode::Nearest;
        state.mag_filter = FilterMode::Nearest;
        state.wrap_s = WrapMode::ClampToEdge;
        state.wrap_t = WrapMode::ClampToEdge;
        let u = crate::math::Lane4::splat_f32(0.5);
        let v = crate::math::Lane4::splat_f32(0.5);
        let out = texture.sample_2d(&state, u, v);
        let rgba: Vec<f32> = out.iter().map(|lane| lane.to_f32s()[0]).collect();
        assert!(close(rgba[0], 1.0), "slice 0 is red: {rgba:?}");
        assert!(close(rgba[1], 0.0), "slice 0 is red: {rgba:?}");
    }

    fn depth_stencil_texture(ctx: &mut GlContext) -> u32 {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::DEPTH24_STENCIL8,
            4,
            4,
            constants::DEPTH_STENCIL,
            constants::UNSIGNED_INT_24_8,
            None,
        );
        tex
    }

    #[test]
    fn depth24_stencil8_texture_blits_depth_to_another_framebuffer() {
        let mut ctx = context(GlApi::WebGl2);
        let src_tex = depth_stencil_texture(&mut ctx);
        let src_fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, src_fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::TEXTURE_2D,
            src_tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_depth(0.25);
        ctx.clear(constants::DEPTH_BUFFER_BIT);

        let dst_tex = depth_stencil_texture(&mut ctx);
        let dst_fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, dst_fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::TEXTURE_2D,
            dst_tex,
            0,
        );
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, src_fbo);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, dst_fbo);
        ctx.blit_framebuffer(
            0,
            0,
            4,
            4,
            0,
            0,
            4,
            4,
            constants::DEPTH_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let depth = ctx.framebuffers.get(&dst_fbo).unwrap().target.depth.as_ref().unwrap();
        assert!(close(depth[0], 0.25), "depth blit copies the source depth: {}", depth[0]);

        // GLES 3.0 rejects a depth blit with LINEAR filtering.
        ctx.blit_framebuffer(
            0,
            0,
            4,
            4,
            0,
            0,
            4,
            4,
            constants::DEPTH_BUFFER_BIT,
            constants::LINEAR,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    }

    #[test]
    fn read_pixels_typed_reads_float_rgba_with_pack_row_length() {
        let mut ctx = context(GlApi::WebGl2);
        ctx.clear_color(0.25, 0.5, 0.75, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.pixel_storei(constants::PACK_ROW_LENGTH, 4);
        let bytes = ctx.read_pixels_typed(0, 0, 2, 2, constants::RGBA, constants::FLOAT);
        // Two rows of a four-texel stride, four f32 channels per texel.
        assert_eq!(bytes.len(), 4 * 4 * 4 * 2);
        let first = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let second = f32::from_le_bytes(bytes[4..8].try_into().unwrap());
        assert!((first - 0.25).abs() < 0.01, "red channel {first}");
        assert!((second - 0.5).abs() < 0.01, "green channel {second}");
        // The unified readback classifies an unreadable format as INVALID_ENUM.
        ctx.read_pixels_typed(0, 0, 1, 1, constants::DEPTH_COMPONENT, constants::FLOAT);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    }

    #[test]
    fn multisample_renderbuffer_storage_validates_samples_and_reports_them() {
        let mut ctx = context(GlApi::WebGl2);
        assert_eq!(ctx.get_parameter(constants::MAX_SAMPLES), ParameterValue::Int(4));
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 4, constants::RGBA8, 4, 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(
            ctx.get_renderbuffer_parameter(
                constants::RENDERBUFFER,
                constants::RENDERBUFFER_SAMPLES
            ),
            ParameterValue::Int(4)
        );
        ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 8, constants::RGBA8, 4, 4);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 1, 0x1234, 4, 4);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        assert_eq!(
            ctx.get_renderbuffer_parameter(
                constants::RENDERBUFFER,
                constants::RENDERBUFFER_SAMPLES
            ),
            ParameterValue::Int(4),
            "a rejected store keeps the previous sample count"
        );
    }

    #[test]
    fn int_2_10_10_10_rev_attributes_decode_normalized() {
        // x = 511, y = 0, z = 0, w = 1 (2-bit signed), packed into one little-endian word.
        let word = 511u32 | (1u32 << 30);
        let bytes = word.to_le_bytes();
        let attrib = ResolvedAttrib {
            slot: 0,
            enabled: true,
            generic: [0.0; 4],
            data_index: 0,
            size: 4,
            comp_size: 4,
            stride: 4,
            offset: 0,
            ty: constants::INT_2_10_10_10_REV,
            normalized: true,
            divisor: 0,
            is_float: false,
        };
        let mut data_slices: [&[u8]; MAX_VERTEX_ATTRIBS] = [&[]; MAX_VERTEX_ATTRIBS];
        data_slices[0] = &bytes;
        let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        GlContext::fetch_attrib_inputs_instanced(
            &[attrib],
            &[],
            &data_slices,
            &[0; 16],
            &[0; 16],
            LaneRuns::classify(&[0; 16]),
            &mut inputs,
        );
        let lanes: Vec<f32> = (0..4).map(|c| inputs[c].to_array()[0]).collect();
        assert!(close(lanes[0], 1.0), "signed x=511 normalizes to 1: {lanes:?}");
        assert!(close(lanes[1], 0.0), "y is zero: {lanes:?}");
        assert!(close(lanes[2], 0.0), "z is zero: {lanes:?}");
        assert!(close(lanes[3], 1.0), "signed w=1 normalizes to 1: {lanes:?}");
    }

    #[test]
    fn force_context_loss_stops_draws_until_restored() {
        let mut ctx = context(GlApi::WebGl1);
        ctx.clear_color(0.0, 0.0, 1.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let before = ctx.framebuffer_rgba8()[0..4].to_vec();
        ctx.force_context_loss();
        assert!(ctx.is_context_lost());
        assert_eq!(ctx.get_error(), constants::CONTEXT_LOST_WEBGL);
        assert!(ctx.read_pixels(0, 0, 1, 1).is_empty(), "a lost context reads nothing");
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(&ctx.framebuffer_rgba8()[0..4], &before[..], "clear is a no-op");
        assert_eq!(
            ctx.get_parameter(constants::MAX_TEXTURE_SIZE),
            ParameterValue::Unsupported
        );
        ctx.restore_context();
        assert!(!ctx.is_context_lost());
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(&ctx.framebuffer_rgba8()[0..3], &[255, 0, 0]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn texture_cube_lod_ext_returns_the_requested_level() {
        let mut ctx = context(GlApi::WebGl1);
        let cube = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
        for face in 0..6u32 {
            let target = constants::TEXTURE_CUBE_MAP_POSITIVE_X + face;
            // Level 0 is red, level 1 is green, so the sampled level is unambiguous.
            ctx.tex_image_2d(
                target,
                0,
                constants::RGBA,
                2,
                2,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                Some(&[255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255]),
            );
            ctx.tex_image_2d(
                target,
                1,
                constants::RGBA,
                1,
                1,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                Some(&[0, 255, 0, 255]),
            );
        }
        ctx.tex_parameteri(
            constants::TEXTURE_CUBE_MAP,
            constants::TEXTURE_MIN_FILTER,
            constants::LINEAR_MIPMAP_LINEAR as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_CUBE_MAP,
            constants::TEXTURE_MAG_FILTER,
            constants::LINEAR as i32,
        );
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvarying vec3 v_dir;\n\
             void main(){v_dir=vec3(a_pos,1.0);gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform samplerCube u_cube;\nvarying vec3 v_dir;\n\
             void main(){gl_FragColor=textureCubeLodEXT(u_cube, v_dir, 1.0);}",
        );
        ctx.use_program(prog);
        let cube_uniform = ctx.get_uniform_location(prog, "u_cube");
        ctx.uniform1i(cube_uniform, 0);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let pixel = center_pixel(&mut ctx);
        assert_eq!(&pixel[0..3], &[0, 255, 0], "textureCubeLodEXT must sample level 1");
    }

    /// Binds a red 2D texture and an array/3D texture to unit 0, then returns the sampled
    /// colour for each `u_layer`, proving the draw reads the sampler's own target.
    #[test]
    fn live_draw_reads_array_and_3d_bindings_not_the_2d_slot() {
        let mut ctx = context(GlApi::WebGl2);
        let red = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, red);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[255, 0, 0, 255]),
        );

        let array = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D_ARRAY, array);
        ctx.tex_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            constants::RGBA8,
            1,
            1,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[0, 255, 0, 255, 0, 0, 255, 255]),
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D_ARRAY,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D_ARRAY,
            constants::TEXTURE_MAG_FILTER,
            constants::NEAREST as i32,
        );

        let vol = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, vol);
        ctx.tex_image_3d(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            1,
            1,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[0, 255, 0, 255, 0, 0, 255, 255]),
        );
        ctx.tex_parameteri(
            constants::TEXTURE_3D,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_3D,
            constants::TEXTURE_MAG_FILTER,
            constants::NEAREST as i32,
        );
        // Keep the red 2D texture bound to the same unit; it must never win the lookup.
        ctx.bind_texture(constants::TEXTURE_2D, red);
        ctx.active_texture(constants::TEXTURE0);

        let array_prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform sampler2DArray u_arr;\nuniform float u_layer;\nout vec4 fragColor;\n\
             void main(){fragColor=texture(u_arr,vec3(v_uv,u_layer));}",
        );
        ctx.use_program(array_prog);
        let arr_loc = ctx.get_uniform_location(array_prog, "u_arr");
        let layer_loc = ctx.get_uniform_location(array_prog, "u_layer");
        ctx.uniform1i(arr_loc, 0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        covering_triangle(&mut ctx);
        ctx.uniform1f(layer_loc, 0.0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(
            &center_pixel(&mut ctx)[0..3],
            &[0, 255, 0],
            "array layer 0 is green"
        );
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform1f(layer_loc, 1.0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(
            &center_pixel(&mut ctx)[0..3],
            &[0, 0, 255],
            "array layer 1 is blue"
        );

        let vol_prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform sampler3D u_vol;\nuniform float u_z;\nout vec4 fragColor;\n\
             void main(){fragColor=texture(u_vol,vec3(v_uv,u_z));}",
        );
        ctx.use_program(vol_prog);
        let vol_loc = ctx.get_uniform_location(vol_prog, "u_vol");
        let z_loc = ctx.get_uniform_location(vol_prog, "u_z");
        ctx.uniform1i(vol_loc, 0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform1f(z_loc, 0.25);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(
            &center_pixel(&mut ctx)[0..3],
            &[0, 255, 0],
            "3D slice 0 is green"
        );
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.uniform1f(z_loc, 0.75);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(
            &center_pixel(&mut ctx)[0..3],
            &[0, 0, 255],
            "3D slice 1 is blue"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// A vertex and a fragment sampler that both number their slot 0 must stay separate.
    #[test]
    fn vertex_and_fragment_samplers_on_slot_zero_do_not_collide() {
        let mut ctx = context(GlApi::WebGl2);
        // Unit 0 holds a red 2D texture; unit 1 holds a green 2D array.
        ctx.active_texture(constants::TEXTURE0);
        let red = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, red);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[255, 0, 0, 255]),
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MAG_FILTER,
            constants::NEAREST as i32,
        );
        ctx.active_texture(constants::TEXTURE1);
        let green = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D_ARRAY, green);
        ctx.tex_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            constants::RGBA8,
            1,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[0, 255, 0, 255]),
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D_ARRAY,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D_ARRAY,
            constants::TEXTURE_MAG_FILTER,
            constants::NEAREST as i32,
        );
        ctx.active_texture(constants::TEXTURE0);

        // Each stage numbers its samplers from 0, so `u_vsTex` and `u_fsTex` share slot 0.
        let prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             uniform sampler2DArray u_vsTex;\nout vec4 v_vs;\n\
             void main(){v_vs=texture(u_vsTex,vec3(0.5,0.5,0.0));\
             gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nin vec4 v_vs;\n\
             uniform sampler2D u_fsTex;\nout vec4 fragColor;\n\
             void main(){fragColor=vec4(texture(u_fsTex,vec2(0.5)).r,v_vs.g,0.0,1.0);}",
        );
        ctx.use_program(prog);
        ctx.uniform1i(ctx.get_uniform_location(prog, "u_fsTex"), 0);
        ctx.uniform1i(ctx.get_uniform_location(prog, "u_vsTex"), 1);

        // Negative control: one shared slot table kept only one unit and one target here.
        let program = ctx.programs.get(&prog).expect("program");
        assert_eq!(&*program.fs_sampler_slots, &[0u8]);
        assert_eq!(&*program.vs_sampler_slots, &[0u8]);
        assert_eq!(program.fs_sampler_units[0], 0);
        assert_eq!(program.vs_sampler_units[0], 1);
        assert_eq!(program.fs_sampler_targets[0], TextureTarget::Tex2D);
        assert_eq!(program.vs_sampler_targets[0], TextureTarget::Tex2DArray);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        covering_triangle(&mut ctx);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(
            &center_pixel(&mut ctx)[0..3],
            &[255, 255, 0],
            "vertex green and fragment red must both read their own texture"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// A draw stores only `5 + vary_stride` floats per vertex, not a fixed 276-byte vertex.
    #[test]
    fn draws_store_compact_clip_vertices_at_the_live_stride() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvarying vec4 v_color;\n\
             void main(){v_color=vec4(a_pos,0.0,1.0);gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision highp float;\nvarying vec4 v_color;\n\
             void main(){gl_FragColor=v_color;}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut vertices = Vec::new();
        for index in 0..300 {
            let x = -1.0 + (index % 20) as f32 * 0.1;
            let y = -1.0 + (index / 20) as f32 * 0.1;
            for value in [x, y] {
                vertices.extend_from_slice(&value.to_le_bytes());
            }
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 300);

        let stride = ctx.clip_verts.stride();
        assert_eq!(stride, 5 + 4, "one vec4 varying keeps 9 floats per vertex");
        assert_eq!(ctx.clip_verts.len(), 300);
        assert_eq!(ctx.clip_verts.flat().len(), 300 * stride);
        // Negative control: the fixed `ClipVertex` this replaced is far larger per vertex.
        assert!(
            size_of::<ClipVertex>() >= 4 * stride * size_of::<f32>(),
            "compact vertex must be at least 4x smaller than ClipVertex"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn query_helpers_report_active_uniform_block_names() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             uniform Camera { vec4 u_eye; };\nuniform Light { vec4 u_pos; };\n\
             void main(){gl_Position=vec4(a_pos+u_eye.xy+u_pos.xy,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nout vec4 fragColor;\n\
             void main(){fragColor=vec4(1.0);}",
        );
        // Declaration order is the block index, as `getUniformBlockIndex` reports it.
        assert_eq!(ctx.get_active_uniform_block_name(prog, 0).as_deref(), Some("Camera"));
        assert_eq!(ctx.get_active_uniform_block_name(prog, 1).as_deref(), Some("Light"));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        assert_eq!(ctx.get_active_uniform_block_name(prog, 2), None);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

        // An unlinked program is a different error, and an unknown id is `INVALID_VALUE`.
        let unlinked = ctx.create_program();
        assert_eq!(ctx.get_active_uniform_block_name(unlinked, 0), None);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        assert_eq!(ctx.get_active_uniform_block_name(9_999, 0), None);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn get_vertex_attrib_reports_every_pointer_property() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, true, 24, 12);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_divisor(0, 2);
        ctx.vertex_attrib_4f(0, 1.0, 2.0, 3.0, 4.0);

        // Every `VERTEX_ATTRIB_ARRAY_*` pname plus the generic value reads the bound VAO.
        let cases = [
            (constants::VERTEX_ATTRIB_ARRAY_ENABLED, ParameterValue::Bool(true)),
            (constants::VERTEX_ATTRIB_ARRAY_SIZE, ParameterValue::Int(3)),
            (constants::VERTEX_ATTRIB_ARRAY_STRIDE, ParameterValue::Int(24)),
            (constants::VERTEX_ATTRIB_ARRAY_TYPE, ParameterValue::Int(constants::FLOAT as i32)),
            (constants::VERTEX_ATTRIB_ARRAY_NORMALIZED, ParameterValue::Bool(true)),
            (constants::VERTEX_ATTRIB_ARRAY_INTEGER, ParameterValue::Bool(false)),
            (constants::VERTEX_ATTRIB_ARRAY_DIVISOR, ParameterValue::Int(2)),
            (constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING, ParameterValue::Int(vbo as i32)),
            (
                constants::CURRENT_VERTEX_ATTRIB,
                ParameterValue::Floats(vec![1.0, 2.0, 3.0, 4.0]),
            ),
        ];
        for (pname, expected) in cases {
            assert_eq!(ctx.get_vertex_attrib(0, pname), Some(expected), "pname {pname:#x}");
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // `vertexAttribIPointer` is the only writer that reports an integer attribute.
        ctx.vertex_attrib_i_pointer(1, 2, constants::INT, 8, 0);
        assert_eq!(
            ctx.get_vertex_attrib(1, constants::VERTEX_ATTRIB_ARRAY_INTEGER),
            Some(ParameterValue::Bool(true))
        );
        assert_eq!(
            ctx.get_vertex_attrib(1, constants::VERTEX_ATTRIB_ARRAY_TYPE),
            Some(ParameterValue::Int(constants::INT as i32))
        );

        // An untouched attribute keeps the WebGL defaults.
        assert_eq!(
            ctx.get_vertex_attrib(2, constants::VERTEX_ATTRIB_ARRAY_SIZE),
            Some(ParameterValue::Int(4))
        );
        assert_eq!(
            ctx.get_vertex_attrib(2, constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING),
            Some(ParameterValue::Int(0))
        );

        let last = MAX_VERTEX_ATTRIBS as u32;
        assert_eq!(ctx.get_vertex_attrib(last, constants::VERTEX_ATTRIB_ARRAY_SIZE), None);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        assert_eq!(ctx.get_vertex_attrib(0, constants::CULL_FACE), None);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    }

    #[test]
    fn get_vertex_attrib_offset_reports_the_pointer_offset() {
        let mut ctx = context(GlApi::WebGl2);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 12);
        assert_eq!(ctx.get_vertex_attrib_offset(0, constants::VERTEX_ATTRIB_ARRAY_POINTER), 12);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // Only `VERTEX_ATTRIB_ARRAY_POINTER` is a valid pname for the offset query.
        assert_eq!(ctx.get_vertex_attrib_offset(0, constants::VERTEX_ATTRIB_ARRAY_SIZE), 0);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        let last = MAX_VERTEX_ATTRIBS as u32;
        assert_eq!(ctx.get_vertex_attrib_offset(last, constants::VERTEX_ATTRIB_ARRAY_POINTER), 0);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn get_uniform_returns_values_in_the_webgl_shape() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision highp float;\nuniform float u_f;\nuniform vec4 u_v;\n\
             uniform mat4 u_m;\nuniform int u_i;\nuniform bool u_b;\n\
             uniform sampler2D u_s;\n\
             void main(){gl_FragColor=u_v*texture2D(u_s,vec2(0.5))*float(u_i)\
             *float(u_b)+u_m[0]+u_f;}",
        );
        ctx.use_program(prog);
        let loc = |ctx: &GlContext, name: &str| ctx.get_uniform_location(prog, name);
        let u_f = loc(&ctx, "u_f");
        let u_v = loc(&ctx, "u_v");
        let u_m = loc(&ctx, "u_m");
        let u_i = loc(&ctx, "u_i");
        let u_b = loc(&ctx, "u_b");
        let u_s = loc(&ctx, "u_s");
        assert!(u_f >= 0 && u_v >= 0 && u_m >= 0 && u_i >= 0 && u_b >= 0 && u_s >= 0);

        ctx.uniform1f(u_f, 0.25);
        ctx.uniform4f(u_v, 0.5, 0.75, 1.0, 0.0);
        let matrix: Vec<f32> = (0..16).map(|value| value as f32 * 0.5).collect();
        ctx.uniform_matrix4fv(u_m, false, &matrix);
        ctx.uniform1i(u_i, 7);
        ctx.uniform1i(u_b, 1);
        ctx.uniform1i(u_s, 3);

        assert_eq!(ctx.get_uniform(prog, u_f), Some(ParameterValue::Float(0.25)));
        assert_eq!(
            ctx.get_uniform(prog, u_v),
            Some(ParameterValue::Floats(vec![0.5, 0.75, 1.0, 0.0]))
        );
        assert_eq!(ctx.get_uniform(prog, u_m), Some(ParameterValue::Floats(matrix.clone())));
        assert_eq!(ctx.get_uniform(prog, u_i), Some(ParameterValue::Int(7)));
        assert_eq!(ctx.get_uniform(prog, u_b), Some(ParameterValue::Bool(true)));
        assert_eq!(ctx.get_uniform(prog, u_s), Some(ParameterValue::Int(3)));

        // An out-of-range or negative location resolves to no value, as `getUniform` allows.
        assert_eq!(ctx.get_uniform(prog, -1), None);
        assert_eq!(ctx.get_uniform(prog, 9_999), None);
        assert_eq!(ctx.get_uniform(9_999, 0), None);
    }

    #[test]
    fn srgb_fbo_round_trips_through_sampling_and_reports_its_encoding() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::SRGB8_ALPHA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        assert_eq!(
            ctx.get_framebuffer_attachment_parameter(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
            ),
            ParameterValue::Int(constants::SRGB as i32)
        );
        ctx.clear_color(0.2159, 0.2159, 0.2159, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        // Unbinding flushes the sRGB plane into the attached texture.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        assert!(
            ctx.textures
                .get(&tex)
                .and_then(|t| t.level_format(0, 0))
                .is_some_and(TexFormat::is_srgb),
            "the sync must keep the sRGB level format"
        );

        let sample = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform sampler2D u_tex;\nout vec4 fragColor;\n\
             void main(){fragColor=vec4(texture(u_tex,v_uv).rgb,1.0);}",
        );
        ctx.use_program(sample);
        let loc = ctx.get_uniform_location(sample, "u_tex");
        ctx.uniform1i(loc, 0);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        covering_triangle(&mut ctx);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let linear = ctx.read_pixels_typed(4, 4, 1, 1, constants::RGBA, constants::FLOAT);
        let red = f32::from_le_bytes(linear[0..4].try_into().unwrap());
        assert!(
            (red - 0.2159).abs() < 0.01,
            "sRGB FBO round-trip must decode to 0.2159, not 0.502: {red}"
        );

        // `texStorage2D(SRGB8_ALPHA8)` must tag its levels so sampling decodes 128.
        let storage = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, storage);
        ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::SRGB8_ALPHA8, 1, 1);
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &[128, 128, 128, 255],
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MAG_FILTER,
            constants::NEAREST as i32,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.bind_texture(constants::TEXTURE_2D, storage);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let stored = ctx.read_pixels_typed(4, 4, 1, 1, constants::RGBA, constants::FLOAT);
        let red = f32::from_le_bytes(stored[0..4].try_into().unwrap());
        assert!(
            (red - 0.2159).abs() < 0.01,
            "texStorage2D(SRGB8_ALPHA8) must decode 128 to 0.2159: {red}"
        );
    }

    #[test]
    fn tex_storage_3d_array_keeps_layers_and_caps_depth() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
        ctx.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 4, constants::RGBA8, 8, 8, 8);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&tex).expect("array texture");
        for level in 0..4 {
            assert_eq!(
                texture.level_depth(0, level),
                8,
                "array level {level} keeps 8 layers"
            );
        }

        let too_deep = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D_ARRAY, too_deep);
        ctx.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 1, constants::RGBA8, 8, 8, 257);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn read_pixels_typed_caps_the_source_read_before_allocating() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            api: GlApi::WebGl2,
            depth: false,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: 4096,
        })
        .expect("context");
        ctx.pixel_storei(constants::PACK_ROW_LENGTH, 1);
        ctx.pixel_storei(constants::PACK_ALIGNMENT, 4);
        let bytes =
            ctx.read_pixels_typed(0, 0, 1 << 20, 1, constants::RGBA, constants::UNSIGNED_BYTE);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert!(bytes.is_empty(), "an over-budget read allocates nothing");

        // Negative control: the same width without PACK_ROW_LENGTH is also rejected.
        ctx.pixel_storei(constants::PACK_ROW_LENGTH, 0);
        let bytes =
            ctx.read_pixels_typed(0, 0, 1 << 20, 1, constants::RGBA, constants::UNSIGNED_BYTE);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert!(bytes.is_empty());
    }

    #[test]
    fn tex_image_3d_integer_source_charges_16_bytes_per_texel() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, tex);
        ctx.tex_image_3d(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            2048,
            2048,
            2,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);

        // Negative control: a small integer upload still fits the budget.
        let small = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, small);
        ctx.tex_image_3d(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            256,
            256,
            2,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// `EXT_texture_filter_anisotropic` answers Chrome's probe: a `1.0` capability, a silent
    /// `texParameterf(1.0)`, `INVALID_VALUE` below it, and the stored value read back.
    #[test]
    fn anisotropic_filter_extension_matches_chrome() {
        let mut ctx = context(GlApi::WebGl2);
        assert_eq!(
            ctx.get_parameter(constants::MAX_TEXTURE_MAX_ANISOTROPY_EXT),
            ParameterValue::Float(1.0)
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT, 1.0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT, 0.0);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        assert_eq!(
            ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT),
            ParameterValue::Float(1.0)
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        // The integer entry point shares the check, and a larger request clamps to the cap.
        ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT, 16);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(
            ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT),
            ParameterValue::Float(1.0)
        );
        // Negative control: an unrelated pname still reports `INVALID_ENUM`.
        ctx.tex_parameteri(constants::TEXTURE_2D, 0x1234, 1);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    }

    #[test]
    fn get_parameter_answers_core_state_and_bindings() {
        let mut ctx = context(GlApi::WebGl2);
        assert_eq!(
            ctx.get_parameter(constants::BLEND),
            ParameterValue::Bool(false)
        );
        ctx.enable(constants::BLEND);
        assert_eq!(
            ctx.get_parameter(constants::BLEND),
            ParameterValue::Bool(true)
        );
        assert_eq!(
            ctx.get_parameter(constants::DEPTH_TEST),
            ParameterValue::Bool(false)
        );
        let buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
        assert_eq!(
            ctx.get_parameter(constants::ARRAY_BUFFER_BINDING),
            ParameterValue::Int(buffer as i32)
        );
        assert_eq!(
            ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_FORMAT),
            ParameterValue::Int(constants::RGBA as i32)
        );
        assert_eq!(
            ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_TYPE),
            ParameterValue::Int(constants::UNSIGNED_BYTE as i32)
        );
        assert_eq!(
            ctx.get_parameter(constants::SAMPLES),
            ParameterValue::Int(0)
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// `VERTEX_ARRAY_BINDING` (0x85B5) reports the bound VAO, which the Boa fast path reads
    /// to decide whether `bindVertexArray` needs a round trip.
    #[test]
    fn get_parameter_reports_the_bound_vertex_array() {
        let mut ctx = context(GlApi::WebGl2);
        assert_eq!(ctx.get_parameter(0x85B5), ParameterValue::Int(0));
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        assert_eq!(ctx.get_parameter(0x85B5), ParameterValue::Int(vao as i32));
        ctx.bind_vertex_array(0);
        assert_eq!(ctx.get_parameter(0x85B5), ParameterValue::Int(0));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// Clear/blend/depth state must answer `getParameter` instead of `INVALID_ENUM`.
    #[test]
    fn get_parameter_reports_clear_blend_and_depth_state() {
        let mut ctx = context(GlApi::WebGl2);
        // Negative control: the defaults are GL's defaults, not `Unsupported`.
        assert_eq!(
            ctx.get_parameter(constants::COLOR_CLEAR_VALUE),
            ParameterValue::Floats(vec![0.0, 0.0, 0.0, 0.0])
        );
        assert_eq!(
            ctx.get_parameter(constants::DEPTH_CLEAR_VALUE),
            ParameterValue::Float(1.0)
        );
        assert_eq!(
            ctx.get_parameter(constants::STENCIL_CLEAR_VALUE),
            ParameterValue::Int(0)
        );
        assert_eq!(
            ctx.get_parameter(constants::DEPTH_RANGE),
            ParameterValue::Floats(vec![0.0, 1.0])
        );

        ctx.clear_color(0.25, 0.5, 0.75, 1.0);
        assert_eq!(
            ctx.get_parameter(constants::COLOR_CLEAR_VALUE),
            ParameterValue::Floats(vec![0.25, 0.5, 0.75, 1.0])
        );
        ctx.blend_color(0.1, 0.2, 0.3, 0.4);
        assert_eq!(
            ctx.get_parameter(constants::BLEND_COLOR),
            ParameterValue::Floats(vec![0.1, 0.2, 0.3, 0.4])
        );
        ctx.clear_depth(0.25);
        ctx.clear_stencil(7);
        ctx.depth_range(0.2, 0.8);
        assert_eq!(
            ctx.get_parameter(constants::DEPTH_CLEAR_VALUE),
            ParameterValue::Float(0.25)
        );
        assert_eq!(
            ctx.get_parameter(constants::STENCIL_CLEAR_VALUE),
            ParameterValue::Int(7)
        );
        assert_eq!(
            ctx.get_parameter(constants::DEPTH_RANGE),
            ParameterValue::Floats(vec![0.2, 0.8])
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn quality_is_exact_by_default_and_balanced_is_opt_in() {
        let mut ctx = context(GlApi::WebGl1);
        assert_eq!(ctx.quality(), GlQuality::exact());
        ctx.set_quality(GlQuality::balanced());
        assert_eq!(ctx.quality(), GlQuality::balanced());
        // The raster toggle follows the context so a later draw sees it immediately.
        assert_eq!(GlQuality::balanced().pressure_downscale_bytes, 48 * 1024 * 1024);
    }

    /// `balanced` lowers the draw-time sampler copy only, so `getTexParameter` still reports
    /// the spec-exact enum and the stored sampler keeps its `Linear` mip mode.
    #[test]
    fn bilinear_mipmaps_preserves_get_tex_parameter() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let pixels = [255u8, 128, 0, 255].repeat(64);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&pixels),
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::LINEAR_MIPMAP_LINEAR as i32,
        );
        ctx.generate_mipmap(constants::TEXTURE_2D);
        ctx.set_quality(GlQuality::balanced());
        assert_eq!(
            ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MIN_FILTER),
            ParameterValue::Int(constants::LINEAR_MIPMAP_LINEAR as i32)
        );
        assert_eq!(
            ctx.textures.get(&tex).expect("texture").sampler.mip_filter,
            MipFilterMode::Linear,
            "the stored sampler must not be mutated"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// Under memory pressure `balanced` box-downsamples a 1024x1024 upload to 512x512
    /// instead of failing with `OUT_OF_MEMORY`.
    #[test]
    fn pressure_downscale_shrinks_a_1024_upload_to_512() {
        let mut ctx = context(GlApi::WebGl2);
        ctx.set_quality(GlQuality { pressure_downscale_bytes: 1 << 20, ..GlQuality::exact() });
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let pixels = vec![128u8; 1024 * 1024 * 4];
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            1024,
            1024,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&pixels),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(
            ctx.textures.get(&tex).expect("texture").base_dims(),
            (512, 512),
            "the upload must be downsampled, not rejected"
        );
    }

    /// Negative control: with the exact quality the same 1024x1024 upload is stored at full
    /// size, so the downscale is genuinely gated by `pressure_downscale_bytes`.
    #[test]
    fn exact_quality_keeps_a_1024_upload_full_size() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let pixels = vec![128u8; 1024 * 1024 * 4];
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            1024,
            1024,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&pixels),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.textures.get(&tex).expect("texture").base_dims(), (1024, 1024));
    }

    /// A context whose vertex shader forwards explicit clip-space positions.
    fn clip_position_context(size: u32) -> GlContext {
        clip_position_context_with_budget(size, DEFAULT_MAX_MEMORY_BYTES)
    }

    /// The clip-position context at an explicit memory budget.
    fn clip_position_context_with_budget(size: u32, max_memory_bytes: usize) -> GlContext {
        let mut ctx = GlContext::new(ContextConfig {
            width: size,
            height: size,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes,
        })
        .expect("context");
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec4 a_clip;\nvarying vec2 v_uv;\
             void main(){v_uv=a_clip.xy*0.5+0.5;gl_Position=a_clip;}",
            "precision mediump float;\nvarying vec2 v_uv;\
             void main(){gl_FragColor=vec4(v_uv,0.25,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
        ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx
    }

    /// Uploads clip-space `verts` as attribute 0 of the bound array buffer.
    fn upload_clip_verts(ctx: &mut GlContext, verts: &[[f32; 4]]) {
        let mut bytes = Vec::with_capacity(verts.len() * 16);
        for vertex in verts {
            for component in vertex {
                bytes.extend_from_slice(&component.to_le_bytes());
            }
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
    }

    /// Uploads `indices` as the bound element array buffer, in 16-bit form.
    fn upload_short_indices(ctx: &mut GlContext, indices: &[u32]) {
        let mut bytes = Vec::with_capacity(indices.len() * 2);
        for index in indices {
            bytes.extend_from_slice(&(*index as u16).to_le_bytes());
        }
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &bytes);
    }

    /// Eight shared vertices spread over a 63k index span, each referenced nine times.
    fn high_span_mesh() -> (Vec<[f32; 4]>, Vec<u32>) {
        let positions = [
            [-0.9f32, -0.8],
            [-0.3, -0.8],
            [0.3, -0.8],
            [0.9, -0.8],
            [-0.9, 0.8],
            [-0.3, 0.8],
            [0.3, 0.8],
            [0.9, 0.8],
        ];
        let slots = [0u32, 9000, 18000, 27000, 36000, 45000, 54000, 63000];
        let mut verts = vec![[0.0f32; 4]; 63_001];
        for (slot, position) in slots.iter().zip(positions) {
            verts[*slot as usize] = [position[0], position[1], 0.0, 1.0];
        }
        let quads = [(0usize, 1, 5, 4), (1, 2, 6, 5), (2, 3, 7, 6)];
        let mut indices = Vec::new();
        // Repeating the three quads keeps every vertex shared while staying inside one chunk.
        for _ in 0..4 {
            for (a, b, c, d) in quads {
                for corner in [a, b, c, a, c, d] {
                    indices.push(slots[corner]);
                }
            }
        }
        (verts, indices)
    }

    /// A scrambled chunk of a 100k-vertex mesh shares its vertices across the whole span, so
    /// the open-addressed path has to find them where the dense span table cannot.
    #[test]
    fn chunked_high_span_draw_shades_each_shared_vertex_once() {
        let vertices = 100_000u32;
        let chunk = 16_384usize;
        let mut verts = vec![[0.0f32; 4]; vertices as usize];
        for (index, vertex) in verts.iter_mut().enumerate() {
            let x = -1.0 + (index % 200) as f32 * 0.01;
            let y = -1.0 + (index / 200) as f32 * 0.002;
            *vertex = [x, y, 0.0, 1.0];
        }
        // 2,731 scattered vertices referenced about six times each, so the span is the mesh.
        let mut state = 12_345u32;
        let mut pool = Vec::new();
        for _ in 0..2_731 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            pool.push(state % vertices);
        }
        let mut indices = Vec::with_capacity(chunk);
        for _ in 0..chunk {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            indices.push(pool[(state as usize) % pool.len()]);
        }

        let mut ctx = clip_position_context(32);
        upload_clip_verts(&mut ctx, &verts);
        let elements = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, elements);
        let mut bytes = Vec::with_capacity(indices.len() * 4);
        for index in &indices {
            bytes.extend_from_slice(&index.to_le_bytes());
        }
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &bytes);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(constants::TRIANGLES, indices.len() as i32, constants::UNSIGNED_INT, 0);
        assert!(ctx.used_verts.len() < 3_000, "{} unique", ctx.used_verts.len());
        assert!(
            ctx.last_vertex_batches < 200,
            "{} batches for 16,384 indices: the span exceeded the dense table",
            ctx.last_vertex_batches
        );

        // Negative control: the same index count without sharing needs every index shaded.
        let sequential: Vec<u32> = (0..indices.len() as u32).collect();
        let mut sequential_bytes = Vec::with_capacity(sequential.len() * 4);
        for index in &sequential {
            sequential_bytes.extend_from_slice(&index.to_le_bytes());
        }
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &sequential_bytes);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(
            constants::TRIANGLES,
            sequential.len() as i32,
            constants::UNSIGNED_INT,
            0,
        );
        assert_eq!(ctx.last_vertex_batches, 1024, "16,384 unshared indices need 1,024 batches");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn high_span_indexed_mesh_dedups_without_changing_pixels() {
        let mut ctx = clip_position_context(32);
        let (verts, indices) = high_span_mesh();
        assert!(indices.len() >= 32);
        upload_clip_verts(&mut ctx, &verts);
        let elements = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, elements);
        upload_short_indices(&mut ctx, &indices);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(
            constants::TRIANGLES,
            indices.len() as i32,
            constants::UNSIGNED_SHORT,
            0,
        );
        assert_eq!(ctx.last_vertex_batches, 1, "eight unique vertices fit one batch");
        let deduped = ctx.read_pixels(0, 0, 32, 32);
        assert!(
            deduped.chunks_exact(4).any(|pixel| pixel != [0, 0, 0, 255]),
            "the shared mesh painted nothing"
        );

        // Reference: one vertex per index, so the same triangles shade without sharing.
        let expanded: Vec<[f32; 4]> = indices.iter().map(|&i| verts[i as usize]).collect();
        upload_clip_verts(&mut ctx, &expanded);
        let sequential: Vec<u32> = (0..expanded.len() as u32).collect();
        upload_short_indices(&mut ctx, &sequential);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements(
            constants::TRIANGLES,
            sequential.len() as i32,
            constants::UNSIGNED_SHORT,
            0,
        );
        assert_eq!(ctx.last_vertex_batches, 5, "72 vertices need five 16-lane batches");
        assert_eq!(deduped, ctx.read_pixels(0, 0, 32, 32), "dedup changed the pixels");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// One triangle of each rejection class: winding, frustum, near plane and behind the eye.
    fn rejection_triangles() -> [[[f32; 4]; 3]; 6] {
        [
            [[-0.9, -0.9, 0.0, 1.0], [0.0, -0.9, 0.0, 1.0], [-0.45, 0.0, 0.0, 1.0]],
            [[0.9, -0.9, 0.0, 1.0], [0.1, -0.9, 0.0, 1.0], [0.5, 0.0, 0.0, 1.0]],
            [[2.0, -0.5, 0.0, 1.0], [3.0, -0.5, 0.0, 1.0], [2.5, 0.5, 0.0, 1.0]],
            [[-0.5, 0.4, -2.0, 1.0], [0.5, 0.4, -2.0, 1.0], [0.0, 0.9, -2.0, 1.0]],
            [[-0.8, 0.1, 0.0, 1.0], [0.8, 0.1, 0.0, 1.0], [0.0, 0.9, 0.0, -1.0]],
            [[0.0, 0.0, 0.0, 1.0], [0.5, 0.5, 0.0, 1.0], [1.0, 1.0, 0.0, 1.0]],
        ]
    }

    #[test]
    fn triangle_reject_drops_only_invisible_triangles() {
        let mut ctx = clip_position_context(32);
        let triangles = rejection_triangles();
        let build = |triangles: &[[[f32; 4]; 3]]| {
            let mut clip = ClipVerts::new();
            clip.begin(0);
            for triangle in triangles {
                for vertex in triangle {
                    clip.flat_mut().extend_from_slice(vertex);
                    clip.flat_mut().push(0.0);
                }
            }
            clip
        };
        let visible = &triangles[..5];

        // Culling off keeps both windings; the frustum rejects still apply.
        let state = ctx.draw_state_snapshot();
        let mut clip = build(visible);
        assert_eq!(clip.len(), 15);
        GlContext::reject_triangle_verts(&mut clip, &state, 32);
        assert_eq!(clip.len(), 9, "front, back and the straddling triangle survive");

        // A zero-area triangle is left for the rasterizer, which drops it for every winding.
        let mut degenerate = build(&triangles[5..]);
        GlContext::reject_triangle_verts(&mut degenerate, &state, 32);
        assert_eq!(degenerate.len(), 3);

        ctx.enable(constants::CULL_FACE);
        ctx.cull_face(constants::BACK);
        let state = ctx.draw_state_snapshot();
        let mut clip = build(visible);
        GlContext::reject_triangle_verts(&mut clip, &state, 32);
        assert_eq!(clip.len(), 6, "the back-facing triangle is culled");

        // Front-face culling keeps exactly the opposite winding.
        ctx.cull_face(constants::FRONT);
        let state = ctx.draw_state_snapshot();
        let mut clip = build(visible);
        GlContext::reject_triangle_verts(&mut clip, &state, 32);
        assert_eq!(clip.len(), 6, "front-face culling keeps the back-facing triangle");

        ctx.cull_face(constants::FRONT_AND_BACK);
        let state = ctx.draw_state_snapshot();
        let mut clip = build(visible);
        GlContext::reject_triangle_verts(&mut clip, &state, 32);
        assert_eq!(clip.len(), 0, "culling both windings drops every triangle");
    }

    #[test]
    fn triangle_reject_keeps_every_visible_pixel() {
        let triangles = rejection_triangles();
        let front = [triangles[0], triangles[4]].concat();
        let back = [triangles[1], triangles[4]].concat();
        for (front_face, expected) in
            [(constants::CCW, &front), (constants::CW, &back)]
        {
            let mut ctx = clip_position_context(32);
            let all = triangles.concat();
            upload_clip_verts(&mut ctx, &all);
            ctx.enable(constants::CULL_FACE);
            ctx.cull_face(constants::BACK);
            ctx.front_face(front_face);
            ctx.clear_color(0.0, 0.0, 0.0, 1.0);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.draw_arrays(constants::TRIANGLES, 0, all.len() as i32);
            let culled = ctx.read_pixels(0, 0, 32, 32);

            // Reference: only the visible triangles, with culling off so nothing is rejected.
            upload_clip_verts(&mut ctx, expected);
            ctx.disable(constants::CULL_FACE);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.draw_arrays(constants::TRIANGLES, 0, expected.len() as i32);
            assert_eq!(
                culled,
                ctx.read_pixels(0, 0, 32, 32),
                "reject changed the pixels for front face {front_face}"
            );
            assert!(
                culled.chunks_exact(4).any(|pixel| pixel != [0, 0, 0, 255]),
                "the visible triangles painted nothing"
            );
        }

        let mut ctx = clip_position_context(32);
        let all = triangles.concat();
        upload_clip_verts(&mut ctx, &all);
        ctx.enable(constants::CULL_FACE);
        ctx.cull_face(constants::FRONT_AND_BACK);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, all.len() as i32);
        let empty = ctx.read_pixels(0, 0, 32, 32);
        assert!(
            empty.chunks_exact(4).all(|pixel| pixel == [0, 0, 0, 255]),
            "culling both windings drew something"
        );
    }

    /// Builds compact clip vertices from explicit clip-space positions.
    fn clip_verts_from(verts: &[[f32; 4]], vary_slots: usize) -> ClipVerts {
        let mut out = ClipVerts::new();
        out.begin(vary_slots);
        for (index, vertex) in verts.iter().enumerate() {
            out.flat_mut().extend_from_slice(vertex);
            out.flat_mut().push(1.0);
            for vary in 0..vary_slots {
                out.flat_mut().push(index as f32 * 0.25 + vary as f32);
            }
        }
        out
    }

    #[test]
    fn fused_triangle_expansion_matches_raw_reject() {
        let verts: Vec<[f32; 4]> = rejection_triangles().concat();
        let ctx = clip_position_context(32);
        let base_state = ctx.draw_state_snapshot();
        let modes = [CullMode::None, CullMode::Back, CullMode::Front, CullMode::FrontAndBack];
        for vary_slots in [0usize, 2, 8] {
            let stride = CLIP_HEADER_FLOATS + vary_slots;
            let remap: Vec<u32> = (0..verts.len() as u32).collect();
            for &mode in &modes {
                for front_face in [FrontFace::Ccw, FrontFace::Cw] {
                    for &(group, len) in &[(1usize, 18usize), (1, 20), (2, 36)] {
                        let mut repeated = Vec::with_capacity(verts.len() * group);
                        for _ in 0..group {
                            repeated.extend_from_slice(&verts);
                        }
                        let unique = clip_verts_from(&repeated, vary_slots);
                        let idx: Vec<u32> =
                            (0..len as u32).map(|i| i % verts.len() as u32).collect();
                        for height in [32u32, 0] {
                            let mut state = base_state;
                            state.cull_mode = mode;
                            state.front_face = front_face;
                            let cull = TriangleCull::for_draw(&state, height, stride);

                            let mut fused = ClipVerts::new();
                            fused.begin(vary_slots);
                            GlContext::expand_dense_vertices(
                                &mut fused, &unique, stride, verts.len(), group, &idx, &remap,
                                0, cull, None,
                            );
                            let mut raw = ClipVerts::new();
                            raw.begin(vary_slots);
                            GlContext::expand_dense_vertices(
                                &mut raw, &unique, stride, verts.len(), group, &idx, &remap, 0,
                                TriangleCull::None, None,
                            );
                            GlContext::reject_triangle_verts(&mut raw, &state, height);
                            assert_eq!(
                                fused.flat(),
                                raw.flat(),
                                "dense vary={vary_slots} mode={mode:?} ff={front_face:?} \
                                 group={group} len={len} height={height}"
                            );

                            let mut fused_sparse = ClipVerts::new();
                            fused_sparse.begin(vary_slots);
                            GlContext::expand_sparse_vertices(
                                &mut fused_sparse, &unique, stride, verts.len(), group, &idx, cull,
                                None,
                            );
                            let mut raw_sparse = ClipVerts::new();
                            raw_sparse.begin(vary_slots);
                            GlContext::expand_sparse_vertices(
                                &mut raw_sparse, &unique, stride, verts.len(), group, &idx,
                                TriangleCull::None, None,
                            );
                            GlContext::reject_triangle_verts(&mut raw_sparse, &state, height);
                            assert_eq!(
                                fused_sparse.flat(),
                                raw_sparse.flat(),
                                "sparse vary={vary_slots} mode={mode:?} ff={front_face:?} \
                                 group={group} len={len} height={height}"
                            );
                        }
                    }
                }
            }
        }
        let unique = clip_verts_from(&verts, 2);
        let idx: Vec<u32> = (0..18u32).collect();
        for (w, h) in [(0i32, 32i32), (32, 0)] {
            let mut state = base_state;
            state.viewport.w = w;
            state.viewport.h = h;
            let cull = TriangleCull::for_draw(&state, 32, 7);
            let mut fused = ClipVerts::new();
            fused.begin(2);
            GlContext::expand_dense_vertices(
                &mut fused, &unique, 7, verts.len(), 1, &idx, &idx, 0, cull, None,
            );
            let mut raw = ClipVerts::new();
            raw.begin(2);
            GlContext::expand_dense_vertices(
                &mut raw, &unique, 7, verts.len(), 1, &idx, &idx, 0, TriangleCull::None, None,
            );
            GlContext::reject_triangle_verts(&mut raw, &state, 32);
            assert_eq!(fused.flat(), raw.flat(), "empty viewport {w}x{h}");
        }
    }

    #[test]
    fn fused_cull_matches_cached_reject_and_preserves_raw_cache() {
        let verts: Vec<[f32; 4]> = rejection_triangles().concat();
        let mut reference = clip_position_context(32);
        let mut fused = clip_position_context_with_budget(32, 2 * 1024 * 1024);
        upload_clip_verts(&mut reference, &verts);
        upload_clip_verts(&mut fused, &verts);
        let modes = [None, Some(constants::BACK), Some(constants::FRONT), Some(constants::FRONT_AND_BACK)];
        for (index, mode) in modes.into_iter().enumerate() {
            for ctx in [&mut reference, &mut fused] {
                match mode {
                    Some(face) => {
                        ctx.enable(constants::CULL_FACE);
                        ctx.cull_face(face);
                    }
                    None => ctx.disable(constants::CULL_FACE),
                }
                ctx.clear_color(0.0, 0.0, 0.0, 1.0);
                ctx.clear(constants::COLOR_BUFFER_BIT);
                ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
            }
            assert_eq!(
                reference.read_pixels(0, 0, 32, 32),
                fused.read_pixels(0, 0, 32, 32),
                "pixels differ for cull mode {mode:?}"
            );
            assert_eq!(
                reference.clip_verts.flat(),
                fused.clip_verts.flat(),
                "clip verts differ for cull mode {mode:?}"
            );
            if index > 0 {
                assert!(reference.clip_cache_hits >= index as u64, "cache must be hit");
            }
        }
        let stride = reference.clip_verts.stride();
        assert!(
            reference
                .clip_cache
                .entries
                .iter()
                .any(|entry| entry.indices.len() == verts.len()
                    && entry.clip.len() == verts.len() * stride),
            "the clip cache must keep the raw pre-cull stream"
        );

        // Indexed dense dedup path: repeat the vertex list so the span is smaller than indices.
        let dense_indices: Vec<u32> =
            (0..verts.len() as u32 * 2).map(|i| i % verts.len() as u32).collect();
        let dense_elements = reference.create_buffer();
        reference.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, dense_elements);
        upload_short_indices(&mut reference, &dense_indices);
        let fused_elements = fused.create_buffer();
        fused.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, fused_elements);
        upload_short_indices(&mut fused, &dense_indices);
        for ctx in [&mut reference, &mut fused] {
            ctx.enable(constants::CULL_FACE);
            ctx.cull_face(constants::BACK);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.draw_elements(
                constants::TRIANGLES,
                dense_indices.len() as i32,
                constants::UNSIGNED_SHORT,
                0,
            );
        }
        assert_eq!(reference.read_pixels(0, 0, 32, 32), fused.read_pixels(0, 0, 32, 32));
        assert_eq!(reference.clip_verts.flat(), fused.clip_verts.flat());
        assert!(reference.clip_cache.entries.iter().any(|entry| {
            entry.indices.len() == dense_indices.len()
                && entry.clip.len() == dense_indices.len() * stride
        }));

        // Indexed sparse dedup path: one far vertex keeps the span at the index count.
        let mut sparse_verts = vec![[0.0f32; 4]; 66];
        sparse_verts[..verts.len()].copy_from_slice(&verts);
        sparse_verts[65] = verts[17];
        let base_indices: Vec<u32> = (0..18u32).collect();
        let mut sparse_indices = Vec::with_capacity(66);
        for _ in 0..3 {
            sparse_indices.extend_from_slice(&base_indices);
        }
        sparse_indices.extend_from_slice(&base_indices[..12]);
        sparse_indices[17] = 65;
        sparse_indices[35] = 65;
        sparse_indices[53] = 65;
        sparse_indices[65] = 65;
        for ctx in [&mut reference, &mut fused] {
            upload_clip_verts(ctx, &sparse_verts);
            let elements = ctx.create_buffer();
            ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, elements);
            upload_short_indices(ctx, &sparse_indices);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.draw_elements(
                constants::TRIANGLES,
                sparse_indices.len() as i32,
                constants::UNSIGNED_SHORT,
                0,
            );
        }
        assert_eq!(reference.read_pixels(0, 0, 32, 32), fused.read_pixels(0, 0, 32, 32));
        assert_eq!(reference.clip_verts.flat(), fused.clip_verts.flat());
        assert!(reference.clip_cache.entries.iter().any(|entry| {
            entry.indices.len() == sparse_indices.len()
                && entry.clip.len() == sparse_indices.len() * stride
        }));
    }

    #[test]
    fn display_box_cap_resizes_the_backing_buffer_and_keeps_logical_state() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 1024,
            height: 1024,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        ctx.set_quality(GlQuality::balanced());
        assert_eq!(ctx.dimensions(), (1024, 1024));
        ctx.set_display_size(800, 600);
        assert_eq!(ctx.dimensions(), (800, 600));
        assert_eq!(ctx.logical_dimensions(), (1024, 1024));
        assert_eq!(ctx.framebuffer_rgba8().len(), 800 * 600 * 4);
        // Logical state keeps reporting the canvas the page asked for.
        assert_eq!(
            ctx.get_parameter(constants::VIEWPORT),
            ParameterValue::Ints(vec![0, 0, 1024, 1024])
        );
        assert_eq!(
            ctx.get_parameter(constants::SCISSOR_BOX),
            ParameterValue::Ints(vec![0, 0, 1024, 1024])
        );

        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\
             void main(){gl_FragColor=vec4(0.2,0.6,0.9,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
        let mut positions = Vec::new();
        for vertex in [
            [-1.0f32, -1.0],
            [1.0, -1.0],
            [-1.0, 1.0],
            [-1.0, 1.0],
            [1.0, -1.0],
            [1.0, 1.0],
        ] {
            for component in vertex {
                positions.extend_from_slice(&component.to_le_bytes());
            }
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &positions);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);

        // A quad covering NDC must reach every backing pixel, and the logical readback must
        // return the full requested size sampled from that buffer.
        let pixels = ctx.read_pixels(0, 0, 1024, 1024);
        assert_eq!(pixels.len(), 1024 * 1024 * 4);
        let painted = &pixels[..4];
        assert_ne!(painted, [0, 0, 0, 255], "the quad painted nothing");
        assert!(
            pixels.chunks_exact(4).all(|pixel| pixel == painted),
            "the quad missed part of the backing buffer"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // A sub-rect and an out-of-bounds read keep the requested logical size.
        let quarter = ctx.read_pixels(0, 0, 400, 300);
        assert_eq!(quarter.len(), 400 * 300 * 4);
        assert!(quarter.chunks_exact(4).all(|pixel| pixel == painted));
        let outside = ctx.read_pixels(-10, -10, 20, 20);
        assert_eq!(outside.len(), 20 * 20 * 4);
        // `PACK_ROW_LENGTH` still lays the resampled rows out, with the gaps left zero.
        ctx.pixel_storei(constants::PACK_ROW_LENGTH, 512);
        let packed = ctx.read_pixels(0, 0, 400, 2);
        assert_eq!(packed.len(), 512 * 2 * 4);
        assert!(packed[..400 * 4].chunks_exact(4).all(|pixel| pixel == painted));
        assert!(packed[400 * 4..512 * 4].iter().all(|byte| *byte == 0));
        ctx.pixel_storei(constants::PACK_ROW_LENGTH, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // The cap only shrinks: a larger box leaves the buffer alone.
        ctx.set_display_size(2048, 2048);
        assert_eq!(ctx.dimensions(), (1024, 1024));
        ctx.set_display_size(0, 600);
        assert_eq!(ctx.dimensions(), (1024, 1024));

        // `resize` re-applies the cap while keeping the viewport in logical coordinates.
        ctx.set_display_size(800, 600);
        ctx.resize(1200, 900).expect("resize");
        assert_eq!(ctx.dimensions(), (800, 600));
        assert_eq!(ctx.logical_dimensions(), (1200, 900));
        assert_eq!(
            ctx.get_parameter(constants::VIEWPORT),
            ParameterValue::Ints(vec![0, 0, 1200, 900])
        );

        // Negative control: the exact quality never caps, so the box is a no-op.
        let mut exact = context(GlApi::WebGl2);
        exact.set_display_size(4, 4);
        assert_eq!(exact.dimensions(), (8, 8));
        assert_eq!(exact.logical_dimensions(), (8, 8));
    }

    /// Two identical static draws shade once: the second reuses the cached vertex output.
    /// A VBO rewrite and a VS uniform change both miss, so the pixels follow the new input.
    #[test]
    fn static_clip_cache_hits_and_invalidates_on_vbo_and_uniform_writes() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nuniform vec2 u_shift;\n\
             void main(){gl_Position=vec4(a_pos+u_shift,0.0,1.0);}",
            "precision highp float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        let shift = ctx.get_uniform_location(prog, "u_shift");
        assert!(shift >= 0, "u_shift location");
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        // A triangle over the left half of the 8x8 target.
        let mut verts = Vec::new();
        for value in [-1.0f32, -1.0, 0.0, -1.0, -1.0, 1.0] {
            verts.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let first = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(ctx.clip_cache_hits, 0, "the first draw must shade");
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw must hit the cache");
        assert_eq!(ctx.read_pixels(0, 0, 8, 8), first, "a hit must be bit-identical");

        // A VBO rewrite bumps the buffer version, so the key misses and the draw reshades.
        let mut moved = Vec::new();
        for value in [0.0f32, -1.0, 1.0, -1.0, 0.0, 1.0] {
            moved.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &moved);
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache_hits, 1, "a VBO write must miss the cache");
        let shifted = ctx.read_pixels(0, 0, 8, 8);
        assert_ne!(shifted, first, "the moved triangle must paint the right half");
        assert_eq!(&shifted[(4 * 4)..(4 * 4 + 4)], &[255, 0, 0, 255], "right half is red");
        assert_eq!(&shifted[0..4], &[0, 0, 0, 0], "left half stays blank");

        // A VS uniform change bumps `uniform_gen`, so the key misses again.
        ctx.uniform2f(shift, -1.0, 0.0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache_hits, 1, "a uniform change must miss the cache");
    }

    /// A cache hit with no rejected triangle borrows the cached stream instead of copying.
    #[test]
    fn clip_cache_hit_borrows_the_cached_stream_without_copying() {
        let mut ctx = clip_position_context(8);
        let verts =
            [[-0.9f32, -0.9, 0.0, 1.0], [0.0, -0.9, 0.0, 1.0], [-0.45, 0.0, 0.0, 1.0]];
        upload_clip_verts(&mut ctx, &verts);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let first = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(ctx.clip_cache_hits, 0, "the first draw shades");
        assert!(!ctx.clip_verts.flat().is_empty(), "the miss filled the scratch");
        ctx.clip_verts.begin(0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw hits the cache");
        assert!(ctx.clip_verts.flat().is_empty(), "the hit borrows the cached stream");
        assert_eq!(ctx.read_pixels(0, 0, 8, 8), first, "the borrowed stream draws the pixels");
        assert_ne!(first, vec![0u8; 64], "the triangle painted pixels");
    }

    /// A back-face-culled repeat draw borrows the cached culled stream without copying.
    #[test]
    fn clip_cache_reuses_culled_stream_without_copying_on_repeat_draw() {
        let mut ctx = clip_position_context(32);
        let triangles = rejection_triangles();
        let verts = [triangles[0], triangles[1]].concat();
        upload_clip_verts(&mut ctx, &verts);
        ctx.enable(constants::CULL_FACE);
        ctx.cull_face(constants::BACK);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
        let first = ctx.read_pixels(0, 0, 32, 32);
        assert_eq!(ctx.clip_cache_hits, 0, "the first draw shades");
        assert_eq!(ctx.clip_cache.entries.len(), 1);
        let stride = ctx.clip_cache.entries[0].stride;
        assert_eq!(ctx.clip_cache.entries[0].clip.len(), verts.len() * stride);
        assert!(ctx.clip_cache.entries[0].culled_key.is_none());

        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
        assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw hits the cache");
        let entry = &ctx.clip_cache.entries[0];
        let state = ctx.draw_state_snapshot();
        assert_eq!(entry.culled_key, Some(ClipRejectKey::new(&state, 32)));
        let mut expected = entry.clip.clone();
        reject_triangle_flat(&mut expected, stride, &state, 32);
        assert_eq!(entry.culled.as_deref(), Some(expected.as_slice()));
        assert_eq!(expected.len(), 3 * stride, "only the front triangle survives");
        assert_eq!(ctx.read_pixels(0, 0, 32, 32), first);

        ctx.clip_verts.begin(0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
        assert_eq!(ctx.clip_cache_hits, 2, "the second repeat hits the cache");
        assert!(ctx.clip_verts.flat().is_empty(), "the hit borrows the culled stream");
        assert_eq!(ctx.read_pixels(0, 0, 32, 32), first);
        assert_eq!(ctx.clip_cache.entries.len(), 1, "no new cache entry was stored");
    }

    /// Cull mode, front face and viewport changes rebuild a cached culled stream from raw.
    #[test]
    fn clip_cache_culled_stream_rejects_again_after_state_changes() {
        let verts = rejection_triangles().concat();
        let mut cached = clip_position_context(32);
        let mut reference = clip_position_context_with_budget(32, 2 * 1024 * 1024);
        upload_clip_verts(&mut cached, &verts);
        upload_clip_verts(&mut reference, &verts);
        for ctx in [&mut cached, &mut reference] {
            ctx.enable(constants::CULL_FACE);
            ctx.cull_face(constants::BACK);
        }
        let draw = |ctx: &mut GlContext| {
            ctx.clear_color(0.0, 0.0, 0.0, 1.0);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
        };
        let assert_entry = |ctx: &GlContext| {
            let entry = &ctx.clip_cache.entries[0];
            let state = ctx.draw_state_snapshot();
            assert_eq!(entry.culled_key, Some(ClipRejectKey::new(&state, 32)));
            let mut expected = entry.clip.clone();
            reject_triangle_flat(&mut expected, entry.stride, &state, 32);
            assert_eq!(entry.culled.as_deref(), Some(expected.as_slice()));
        };
        draw(&mut cached);
        draw(&mut reference);
        draw(&mut cached);
        draw(&mut reference);
        assert_eq!(cached.clip_cache_hits, 1);
        assert_eq!(cached.read_pixels(0, 0, 32, 32), reference.read_pixels(0, 0, 32, 32));
        let raw_clip = cached.clip_cache.entries[0].clip.clone();
        let stride = cached.clip_cache.entries[0].stride;
        assert_eq!(raw_clip.len(), verts.len() * stride);

        let mut previous_key = cached.clip_cache.entries[0].culled_key;
        let mut previous_culled = cached.clip_cache.entries[0].culled.clone();
        let changes: [fn(&mut GlContext); 3] = [
            |ctx| ctx.cull_face(constants::FRONT),
            |ctx| ctx.front_face(constants::CW),
            |ctx| ctx.viewport(0, 0, 0, 32),
        ];
        for (index, change) in changes.into_iter().enumerate() {
            for ctx in [&mut cached, &mut reference] {
                change(ctx);
            }
            draw(&mut cached);
            draw(&mut reference);
            assert_eq!(cached.clip_cache_hits, 2 + index as u64, "cache hit skips shading");
            assert_eq!(cached.clip_cache.entries.len(), 1, "state changes keep one entry");
            assert_eq!(cached.clip_cache.entries[0].clip, raw_clip, "raw stream preserved");
            assert_eq!(cached.clip_verts.flat(), reference.clip_verts.flat());
            assert_eq!(
                cached.read_pixels(0, 0, 32, 32),
                reference.read_pixels(0, 0, 32, 32),
                "stale culled geometry for state change {index}"
            );
            assert_entry(&cached);
            let key = cached.clip_cache.entries[0].culled_key;
            let culled = cached.clip_cache.entries[0].culled.clone();
            assert_ne!(key, previous_key, "state change must invalidate the culled key");
            assert_ne!(culled, previous_culled, "state change must rebuild the culled stream");
            previous_key = key;
            previous_culled = culled;
        }
        assert!(
            cached.clip_cache.entries[0]
                .culled
                .as_deref()
                .is_some_and(|culled| culled.is_empty()),
            "the negative viewport clears the culled stream"
        );
    }

    /// Consecutive buffer rewrites skip clip-cache hashing and stores, then recover when static.
    #[test]
    fn consecutive_buffer_rewrites_skip_clip_cache_stores_until_static_again() {
        let mut ctx = clip_position_context(8);
        let encode = |verts: &[[f32; 4]]| -> Vec<u8> {
            let mut bytes = Vec::with_capacity(verts.len() * 16);
            for vertex in verts {
                for value in vertex {
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
            }
            bytes
        };
        let left = [[-0.9f32, -0.9, 0.0, 1.0], [0.0, -0.9, 0.0, 1.0], [-0.45, 0.0, 0.0, 1.0]];
        let right = [[0.9f32, -0.9, 0.0, 1.0], [0.0, -0.9, 0.0, 1.0], [0.45, 0.0, 0.0, 1.0]];
        let top = [[-0.8f32, 0.2, 0.0, 1.0], [0.0, 0.2, 0.0, 1.0], [-0.4, 0.9, 0.0, 1.0]];
        upload_clip_verts(&mut ctx, &left);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache.entries.len(), 1, "first draw stores one entry");
        ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &encode(&right));
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache.entries.len(), 2, "the first rewrite stores its entry");
        ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &encode(&top));
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache.entries.len(), 2, "consecutive rewrites skip stores");
        ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &encode(&right));
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache.entries.len(), 2, "rewrites keep skipping stores");
        assert_eq!(ctx.clip_cache_hits, 0, "dynamic draws never hit");
        let painted = ctx.read_pixels(0, 0, 8, 8);
        assert_ne!(painted, vec![0u8; 64], "dynamic draws still paint");
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache.entries.len(), 3, "static draw stores again");
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache_hits, 1, "static repeat hits again");
        assert_eq!(ctx.read_pixels(0, 0, 8, 8), painted, "recovered cache matches pixels");
    }

    /// A small tiled quad reports a dirty rect enclosing only its own 32x32 tiles, and
    /// `take_dirty` resets the frame bitset for the next frame.
    #[test]
    fn frame_dirty_rect_tracks_only_the_drawn_tiles() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 256,
            height: 256,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision highp float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        // Top-left pixel boundary to clip space for the 256-wide target.
        let cx = |px: f32| px / 256.0 * 2.0 - 1.0;
        let cy = |py: f32| 1.0 - py / 256.0 * 2.0;
        let mut verts = Vec::new();
        for (x, y) in [(64.0f32, 64.0f32), (96.0, 64.0), (64.0, 96.0)] {
            verts.extend_from_slice(&cx(x).to_le_bytes());
            verts.extend_from_slice(&cy(y).to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);

        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        // Start the frame tracker clean so the draw's tiles are the only ones reported.
        ctx.default_target.clear_frame_dirty_tiles();
        assert_eq!(ctx.frame_dirty_rect(), None, "a clean frame has no rect");
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(
            ctx.frame_dirty_rect(),
            Some([64, 64, 32, 32]),
            "the dirty rect must cover only the drawn 32x32 tile"
        );
        assert!(ctx.take_dirty(), "the draw marks the canvas dirty");
        assert_eq!(ctx.frame_dirty_rect(), None, "take_dirty resets the frame bitset");
    }

    /// Syncing one scalar plane leaves the other deferred and dirty until its own bit syncs.
    #[test]
    fn sync_fbo_mask_materializes_only_requested_scalar_planes() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 4,
            height: 4,
            api: GlApi::WebGl2,
            depth: true,
            stencil: true,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        let color = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, color);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let depth = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT24, 4, 4);
        let stencil = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, stencil);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::STENCIL_INDEX8, 4, 4);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            color,
            0,
        );
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::RENDERBUFFER,
            depth,
        );
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::STENCIL_ATTACHMENT,
            constants::RENDERBUFFER,
            stencil,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear_depth(0.25);
        ctx.clear_stencil(7);
        ctx.clear(
            constants::COLOR_BUFFER_BIT
                | constants::DEPTH_BUFFER_BIT
                | constants::STENCIL_BUFFER_BIT,
        );
        {
            let target = &ctx.framebuffers.get(&fbo).expect("fbo").target;
            assert!(target.is_depth_deferred());
            assert!(target.is_stencil_deferred());
        }
        // A color-only sync uploads the color plane and touches no scalar plane.
        ctx.sync_fbo_mask(fbo, 1);
        {
            let entry = ctx.framebuffers.get(&fbo).expect("fbo");
            assert!(entry.target.is_depth_deferred());
            assert!(entry.target.is_stencil_deferred());
            assert_eq!(
                entry.fbo_dirty_mask & (FBO_DEPTH_DIRTY_BIT | FBO_STENCIL_DIRTY_BIT),
                FBO_DEPTH_DIRTY_BIT | FBO_STENCIL_DIRTY_BIT
            );
        }
        // A depth-only sync materializes depth but leaves stencil deferred and dirty.
        ctx.sync_fbo_mask(fbo, FBO_DEPTH_DIRTY_BIT);
        {
            let entry = ctx.framebuffers.get(&fbo).expect("fbo");
            assert!(!entry.target.is_depth_deferred());
            assert!(entry.target.is_stencil_deferred());
            assert_eq!(entry.fbo_dirty_mask & FBO_STENCIL_DIRTY_BIT, FBO_STENCIL_DIRTY_BIT);
        }
        let depth_bytes = &ctx.renderbuffers.get(&depth).expect("depth rb").data;
        assert_eq!(f32::from_le_bytes(depth_bytes[0..4].try_into().unwrap()), 0.25);
        assert!(
            ctx.renderbuffers.get(&stencil).expect("stencil rb").data.iter().all(|&b| b == 0),
            "stencil was not uploaded yet"
        );
        ctx.sync_fbo_mask(fbo, FBO_STENCIL_DIRTY_BIT);
        {
            let entry = ctx.framebuffers.get(&fbo).expect("fbo");
            assert!(!entry.target.is_depth_deferred());
            assert!(!entry.target.is_stencil_deferred());
            assert_eq!(entry.fbo_dirty_mask & (FBO_DEPTH_DIRTY_BIT | FBO_STENCIL_DIRTY_BIT), 0);
        }
        assert!(
            ctx.renderbuffers.get(&stencil).expect("stencil rb").data.iter().all(|&b| b == 7)
        );
    }

    /// A display-capped readback prices the logical resample buffer and the packed result
    /// against the budget before either allocates, so a huge request commits no memory.
    #[test]
    fn display_capped_read_pixels_rejects_over_budget_before_allocating() {
        let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, 1024 * 1024);
        ctx.set_quality(GlQuality::balanced());
        ctx.set_display_size(1, 1);
        ctx.resize(4096, 4096).expect("a display-capped resize keeps a 1x1 backing");
        assert_eq!((ctx.default_target.width, ctx.default_target.height), (1, 1));
        let used = ctx.memory_used_bytes();

        // 4096 x 4096 x 4 B = 64 MB logical against a 1 MiB budget, from a 1x1 backing read.
        let bytes = ctx.read_pixels(0, 0, 4096, 4096);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert!(bytes.is_empty(), "an over-budget capped read returns nothing");
        assert_eq!(ctx.memory_used_bytes(), used, "a rejected read retains no buffer");

        // A request whose logical size overflows `usize` must be rejected, not abort.
        let bytes = ctx.read_pixels(0, 0, i32::MAX, i32::MAX);
        assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
        assert!(bytes.is_empty());

        // Negative control: a request that fits the budget still returns the logical size.
        let bytes = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(bytes.len(), 8 * 8 * 4);
    }

    /// `clearBufferfv(COLOR, slot, …)` indexes `drawBuffers`, and a `NONE` slot clears nothing.
    #[test]
    fn clear_bufferfv_clears_the_draw_buffer_slot() {
        let mut ctx = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
        ctx.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 1.0]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);

        let first = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, first);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let second = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, second);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            first,
            0,
        );
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT1,
            constants::TEXTURE_2D,
            second,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        // Slot 1 writes COLOR_ATTACHMENT0 once the slots are reordered.
        ctx.draw_buffers(&[constants::COLOR_ATTACHMENT1, constants::COLOR_ATTACHMENT0]);
        ctx.clear_bufferfv(constants::COLOR, 1, &[0.0, 1.0, 0.0, 1.0]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.sync_framebuffer(fbo);
        let center = (2 * 4 + 2) * 4;
        let (_, _, attached0) = ctx
            .textures
            .get(&first)
            .and_then(|tex| tex.copy_rgba8(0, 0))
            .expect("attachment 0");
        assert_eq!(&attached0[center..center + 4], &[0, 255, 0, 255]);
        let (_, _, attached1) = ctx
            .textures
            .get(&second)
            .and_then(|tex| tex.copy_rgba8(0, 0))
            .expect("attachment 1");
        assert_eq!(&attached1[center..center + 4], &[0, 0, 0, 0], "slot 0 was not cleared");

        // A `NONE` slot clears nothing and raises no error.
        ctx.draw_buffers(&[constants::NONE, constants::COLOR_ATTACHMENT0]);
        ctx.clear_bufferfv(constants::COLOR, 0, &[0.0, 0.0, 1.0, 1.0]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.sync_framebuffer(fbo);
        let (_, _, attached0) = ctx
            .textures
            .get(&first)
            .and_then(|tex| tex.copy_rgba8(0, 0))
            .expect("attachment 0");
        assert_eq!(&attached0[center..center + 4], &[0, 255, 0, 255], "a NONE slot is a no-op");

        // Negative controls: an out-of-range slot and an indexed depth clear are INVALID_VALUE.
        ctx.clear_bufferfv(constants::COLOR, 4, &[0.0, 0.0, 1.0, 1.0]);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        ctx.clear_bufferfv(constants::DEPTH, 1, &[1.0]);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    /// `readBuffer(NONE)` makes every read path raise `INVALID_OPERATION`.
    #[test]
    fn read_buffer_none_rejects_every_read_path() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        // Negative control: the unset read buffer still reads the back plane.
        assert_eq!(ctx.read_pixels(0, 0, 1, 1).len(), 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        ctx.read_buffer(constants::NONE);
        assert!(ctx.read_pixels(0, 0, 1, 1).is_empty());
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::RGBA8, 0, 0, 4, 4);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 4, 4);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 0, 0, 0, 0, 0, 4, 4);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.blit_framebuffer(
            0,
            0,
            4,
            4,
            0,
            0,
            4,
            4,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        // A depth-only blit does not touch the color read buffer.
        ctx.blit_framebuffer(
            0,
            0,
            4,
            4,
            0,
            0,
            4,
            4,
            constants::DEPTH_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // Negative control: `readBuffer(BACK)` restores the default plane.
        ctx.read_buffer(constants::BACK);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1).len(), 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// `framebufferTexture2D` rejects a negative level and a texture/target mismatch.
    #[test]
    fn framebuffer_texture_2d_validates_level_and_target() {
        let mut ctx = context(GlApi::WebGl2);
        let flat = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, flat);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let cube = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
        ctx.tex_image_2d(
            constants::TEXTURE_CUBE_MAP_POSITIVE_X,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);

        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            flat,
            -1,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        assert!(
            ctx.framebuffers.get(&fbo).is_some_and(|fbo| fbo.colors[0].is_none()),
            "a rejected level must not attach"
        );

        // Negative control: level 0 attaches and completes.
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            flat,
            0,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );

        // A cube texture cannot be attached through `TEXTURE_2D`.
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            cube,
            0,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        // Negative control: the matching cube face is accepted.
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_CUBE_MAP_POSITIVE_X,
            cube,
            0,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// `generateMipmap` caps the chain at the `texStorage` level count and needs level 0.
    #[test]
    fn generate_mipmap_honors_immutable_levels_and_level_zero() {
        let mut ctx = context(GlApi::WebGl2);
        let single = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, single);
        ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 256, 256);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let base = ctx.textures.get(&single).expect("texture").byte_size();
        assert_eq!(base, 256 * 256 * 4);
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&single).expect("texture");
        assert_eq!(texture.mip_count(), 1, "texStorage2D(levels = 1) fixes one level");
        assert_eq!(texture.byte_size(), base, "no sub-level was allocated");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        // Negative control: four immutable levels cap the generated chain at four.
        let four = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, four);
        ctx.tex_storage_2d(constants::TEXTURE_2D, 4, constants::RGBA8, 256, 256);
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&four).expect("texture");
        assert_eq!(texture.mip_count(), 4);
        assert_eq!(
            texture.byte_size(),
            (256 * 256 + 128 * 128 + 64 * 64 + 32 * 32) * 4
        );

        // A texture with no level 0, and an empty level 0, are INVALID_OPERATION.
        let empty = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, empty);
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            0,
            0,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    }

    /// `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT` are 3D state and do not reach 2D uploads.
    #[test]
    fn unpack_image_state_is_ignored_on_a_2d_upload() {
        let mut ctx = context(GlApi::WebGl2);
        ctx.pixel_storei(constants::UNPACK_SKIP_IMAGES, 1);
        ctx.pixel_storei(constants::UNPACK_IMAGE_HEIGHT, 8);
        let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| (i % 251) as u8).collect();
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&pixels),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let (w, h, stored) = ctx
            .textures
            .get(&tex)
            .and_then(|tex| tex.copy_rgba8(0, 0))
            .expect("level 0");
        assert_eq!((w, h), (4, 4));
        assert_eq!(stored, pixels, "the 2D upload keeps its pixels");

        // `texSubImage2D` ignores the same state.
        let patch = [9u8; 2 * 2 * 4];
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            1,
            1,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &patch,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let (_, _, stored) = ctx
            .textures
            .get(&tex)
            .and_then(|tex| tex.copy_rgba8(0, 0))
            .expect("level 0");
        assert_eq!(&stored[(4 + 1) * 4..(4 + 1) * 4 + 4], &[9, 9, 9, 9]);

        // Negative control: `texImage3D` still honors them, so a 4x4 image is too short.
        let volume = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, volume);
        ctx.tex_image_3d(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            4,
            4,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&pixels),
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    /// Back-face stencil state must reach a back-facing triangle, not only the front face.
    #[test]
    fn stencil_ops_separate_drive_each_face() {
        let mut ctx = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
        let color = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, color);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let stencil = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, stencil);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::STENCIL_INDEX8, 4, 4);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            color,
            0,
        );
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::STENCIL_ATTACHMENT,
            constants::RENDERBUFFER,
            stencil,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );

        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision highp float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut verts = Vec::new();
        // One CCW (front) and one CW (back) triangle, both covering the whole viewport.
        for (x, y) in [
            (-1.0f32, -1.0f32),
            (3.0, -1.0),
            (-1.0, 3.0),
            (-1.0, -1.0),
            (-1.0, 3.0),
            (3.0, -1.0),
        ] {
            verts.extend_from_slice(&x.to_le_bytes());
            verts.extend_from_slice(&y.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.viewport(0, 0, 4, 4);
        ctx.enable(constants::STENCIL_TEST);
        ctx.stencil_func(constants::ALWAYS, 0, 0xFF);
        ctx.stencil_mask(0xFF);
        ctx.color_mask(false, false, false, false);
        ctx.clear_stencil(0);
        ctx.clear(constants::STENCIL_BUFFER_BIT);

        ctx.stencil_op_separate(
            constants::FRONT,
            constants::KEEP,
            constants::KEEP,
            constants::INCR,
        );
        ctx.stencil_op_separate(constants::BACK, constants::KEEP, constants::KEEP, constants::DECR);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        ctx.sync_framebuffer(fbo);
        assert_eq!(ctx.renderbuffers[&stencil].data[5], 0, "front INCR then back DECR");

        // Negative control: one shared op increments twice, proving both faces drew.
        ctx.clear_stencil(0);
        ctx.clear(constants::STENCIL_BUFFER_BIT);
        ctx.stencil_op_separate(constants::BACK, constants::KEEP, constants::KEEP, constants::INCR);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        ctx.sync_framebuffer(fbo);
        assert_eq!(ctx.renderbuffers[&stencil].data[5], 2, "both faces incremented");
    }

    /// `bindBufferRange` starts the block at its byte offset and validates the range.
    #[test]
    fn bind_buffer_range_slices_the_block_offset() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            ES3_VS,
            "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
        );
        let ubo = ctx.create_buffer();
        let block = ctx.get_uniform_block_index(prog, "Block");
        let mut data = rgba_bytes([1.0, 0.0, 0.0, 1.0]);
        data.extend(rgba_bytes([0.0, 1.0, 0.0, 1.0]));
        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
        ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, 16, 16);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.uniform_block_binding(prog, block, 0);
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let off = fs_offset_of(&ctx, prog, "Block.tint");
        let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
        assert_eq!(&fs[off..off + 4], &[0.0, 1.0, 0.0, 1.0], "the range starts at byte 16");

        // Negative controls: a zero size and a range past the end are INVALID_VALUE.
        ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, 0, 0);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, 16, 32);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    /// `getShaderParameter(SHADER_TYPE)` and `getProgramParameter(ATTACHED_SHADERS)`.
    #[test]
    fn shader_and_program_parameters_report_type_and_attached_count() {
        let mut ctx = context(GlApi::WebGl2);
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        assert_eq!(
            ctx.get_shader_parameter(vs, constants::SHADER_TYPE),
            Some(constants::VERTEX_SHADER as i32)
        );
        assert_eq!(
            ctx.get_shader_parameter(fs, constants::SHADER_TYPE),
            Some(constants::FRAGMENT_SHADER as i32)
        );
        assert_eq!(
            ctx.get_shader_parameter(vs, constants::COMPILE_STATUS),
            Some(0),
            "an uncompiled shader reports COMPILE_STATUS false"
        );
        let prog = ctx.create_program();
        assert_eq!(ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS), Some(0));
        ctx.attach_shader(prog, vs);
        assert_eq!(ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS), Some(1));
        ctx.attach_shader(prog, fs);
        assert_eq!(ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS), Some(2));
        // Negative control: attaching the same shader twice does not raise the count.
        ctx.attach_shader(prog, vs);
        assert_eq!(ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS), Some(2));
        ctx.detach_shader(prog, vs);
        assert_eq!(ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS), Some(1));
        assert_eq!(ctx.get_shader_parameter(0, constants::SHADER_TYPE), None);
        assert_eq!(ctx.get_program_parameter(prog, constants::SHADER_TYPE), None);
    }

    /// A same-size resize still clears the drawing buffer color, depth, and stencil.
    #[test]
    fn resize_clears_the_drawing_buffer_at_the_same_size() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 4,
            height: 4,
            api: GlApi::WebGl2,
            depth: true,
            stencil: true,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        ctx.clear_color(1.0, 0.0, 0.0, 0.25);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.clear_depth(0.25);
        ctx.clear(constants::DEPTH_BUFFER_BIT);
        ctx.clear_stencil(7);
        ctx.clear(constants::STENCIL_BUFFER_BIT);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 64]);
        ctx.resize(4, 4).expect("same-size resize");
        assert_eq!(
            ctx.read_pixels(0, 0, 1, 1),
            vec![0, 0, 0, 0],
            "same-size resize must clear color"
        );
        ctx.default_target.materialize_all();
        assert!(ctx.default_target.depth.as_ref().expect("depth").iter().all(|d| *d == 1.0));
        assert!(ctx.default_target.stencil.as_ref().expect("stencil").iter().all(|s| *s == 0));

        // Negative control: a changed size still resets the drawing buffer.
        ctx.clear_color(0.0, 1.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.resize(8, 8).expect("resize");
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 0]);
    }

    /// `texSubImage3D` updates only the selected layer of a `TEXTURE_2D_ARRAY`.
    #[test]
    fn tex_sub_image_3d_writes_only_the_selected_array_layer() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
        ctx.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 1, constants::RGBA8, 2, 2, 2);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let blue = [0u8, 0, 255, 255].repeat(4);
        ctx.tex_sub_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            0,
            0,
            1,
            2,
            2,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &blue,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let texture = ctx.textures.get(&tex).expect("array texture");
        let mut layer0 = vec![1u8; 16];
        let mut layer1 = vec![0u8; 16];
        assert!(texture.copy_layer_rgba8_flipped(0, 0, &mut layer0));
        assert!(texture.copy_layer_rgba8_flipped(0, 1, &mut layer1));
        assert!(layer0.iter().all(|b| *b == 0), "slice z=0 was modified");
        assert_eq!(layer1, blue, "slice z=1 was not updated");
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

        // Negative controls: a negative slice and a zero depth are INVALID_VALUE.
        ctx.tex_sub_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            0,
            0,
            -1,
            1,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &[255, 0, 0, 255],
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        ctx.tex_sub_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            0,
            0,
            0,
            1,
            1,
            0,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &[255, 0, 0, 255],
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    /// An overlapping same-FBO blit snapshots the source so it never smears pixels.
    #[test]
    fn same_fbo_overlapping_blit_copies_from_a_snapshot() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.enable(constants::SCISSOR_TEST);
        ctx.scissor(0, 0, 4, 4);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.scissor(4, 0, 4, 4);
        ctx.clear_color(0.0, 0.0, 1.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.disable(constants::SCISSOR_TEST);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo);
        ctx.blit_framebuffer(
            0,
            0,
            4,
            4,
            2,
            0,
            6,
            4,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = ctx.read_pixels(0, 0, 8, 4);
        for row in 0..4 {
            let base = row * 8 * 4;
            for col in 0..8 {
                let px = &pixels[base + col * 4..base + col * 4 + 4];
                let want: [u8; 4] = if col < 6 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
                assert_eq!(px, &want, "row {row} col {col}");
            }
        }
    }

    /// Specialized fragment variants are reused on repeat draws and dropped on relink.
    #[test]
    fn fs_spec_cache_reuses_variants_and_relink_invalidates() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(&mut ctx, FOG_VS, FOG_FS);
        covering_triangle(&mut ctx);
        ctx.use_program(prog);
        let off = draw_fog(&mut ctx, prog, 0.0);
        assert_eq!(ctx.programs.get(&prog).expect("program").fs_spec_cache.len(), 1);
        assert_eq!(draw_fog(&mut ctx, prog, 0.0), off);
        assert_eq!(
            ctx.programs.get(&prog).expect("program").fs_spec_cache.len(),
            1,
            "repeat draws must reuse the cached variant"
        );
        let on = draw_fog(&mut ctx, prog, 1.0);
        assert_ne!(on, off, "the fog gate must change the pixel");
        assert_eq!(ctx.programs.get(&prog).expect("program").fs_spec_cache.len(), 2);
        assert_eq!(draw_fog(&mut ctx, prog, 1.0), on);
        assert_eq!(ctx.programs.get(&prog).expect("program").fs_spec_cache.len(), 2);
        assert_eq!(off, draw_fog_base(&mut ctx, prog, 0.0));
        assert_eq!(on, draw_fog_base(&mut ctx, prog, 1.0));

        // Relinking the same source drops every cached specialization.
        assert!(ctx.link_program(prog));
        assert!(ctx.programs.get(&prog).expect("program").fs_spec_cache.is_empty());
        assert_eq!(draw_fog(&mut ctx, prog, 0.0), off);
        assert_eq!(ctx.programs.get(&prog).expect("program").fs_spec_cache.len(), 1);
        assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    }

    /// Draw buffers outside `drawBuffers` stay unuploaded; only mapped planes sync.
    #[test]
    fn mrt_draw_buffers_subset_leaves_untouched_attachment_unuploaded() {
        let mut ctx = context(GlApi::WebGl2);
        let mut textures = [0u32; 3];
        for texture in &mut textures {
            let id = ctx.create_texture();
            *texture = id;
            ctx.bind_texture(constants::TEXTURE_2D, id);
            ctx.tex_image_2d(
                constants::TEXTURE_2D,
                0,
                constants::RGBA8,
                2,
                2,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                None,
            );
        }
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        for (index, &texture) in textures.iter().enumerate() {
            ctx.framebuffer_texture_2d(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0 + index as u32,
                constants::TEXTURE_2D,
                texture,
                0,
            );
        }
        ctx.draw_buffers(&[
            constants::COLOR_ATTACHMENT1,
            constants::NONE,
            constants::COLOR_ATTACHMENT2,
        ]);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        assert!(ctx.dirty_fbos.contains(&fbo), "binding away must stay lazy");
        ctx.sync_framebuffer(fbo);
        assert!(ctx.dirty_fbos.is_empty());
        let first_pixel = |ctx: &GlContext, id: u32| -> [u8; 4] {
            let (_, _, bytes) = ctx
                .textures
                .get(&id)
                .and_then(|texture| texture.copy_rgba8(0, 0))
                .expect("texture readback");
            [bytes[0], bytes[1], bytes[2], bytes[3]]
        };
        assert_eq!(
            first_pixel(&ctx, textures[0]),
            [0, 0, 0, 0],
            "attachment outside drawBuffers must stay untouched"
        );
        assert_eq!(first_pixel(&ctx, textures[1]), [255, 0, 0, 255]);
        assert_eq!(first_pixel(&ctx, textures[2]), [255, 0, 0, 255]);
    }

    /// A blit reads the FBO target directly; sampling the attachment uploads it lazily.
    #[test]
    fn blit_reads_target_without_upload_and_sampling_syncs_attachment() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, 0);
        ctx.blit_framebuffer(
            0,
            0,
            4,
            4,
            0,
            0,
            4,
            4,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
        let (_, _, bytes) = ctx
            .textures
            .get(&tex)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("texture readback");
        assert_eq!(
            &bytes[0..4],
            &[0, 0, 0, 0],
            "blit must read the target instead of uploading the texture"
        );

        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_tex;\n\
             void main(){gl_FragColor=texture2D(u_tex,v_uv);}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 4, 4);
        let location = ctx.get_uniform_location(prog, "u_tex");
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.uniform1i(location, 0);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.read_pixels(2, 2, 1, 1), vec![255, 0, 0, 255]);
        assert!(ctx.dirty_fbos.is_empty(), "sampling must sync the attachment");
    }

    /// Reattaching or overwriting an attachment flushes pending pixels before the refresh.
    #[test]
    fn fbo_reattach_and_texture_overwrite_keep_latest_pixels() {
        let mut ctx = context(GlApi::WebGl2);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        // Reattaching while dirty syncs first, so the refresh keeps the red clear.
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        let (_, _, bytes) = ctx
            .textures
            .get(&tex)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("texture readback");
        assert_eq!(&bytes[0..4], &[255, 0, 0, 255]);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.clear_color(0.0, 1.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let blue = [0u8, 0, 255, 255].repeat(4);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&blue),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 255, 255]);
    }

    /// A cached clip entry keys on the VAO layout, so moving an attribute offset re-draws.
    #[test]
    fn clip_cache_rekeys_when_vao_layout_changes_without_buffer_write() {
        let mut ctx = clip_position_context(8);
        let verts = [
            [-0.9f32, -0.9, 0.0, 1.0],
            [-0.1, -0.9, 0.0, 1.0],
            [-0.5, 0.9, 0.0, 1.0],
            [0.1, -0.9, 0.0, 1.0],
            [0.9, -0.9, 0.0, 1.0],
            [0.5, 0.9, 0.0, 1.0],
        ];
        upload_clip_verts(&mut ctx, &verts);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let left = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(ctx.clip_cache_hits, 0, "the first draw shades");
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw hits the cache");
        assert_eq!(ctx.read_pixels(0, 0, 8, 8), left, "the hit is bit-identical");

        // Moving the attribute offset changes only the VAO layout, never the buffer version.
        ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 48);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.clip_cache_hits, 1, "a VAO layout change must miss the cache");
        let right = ctx.read_pixels(0, 0, 8, 8);
        assert_ne!(right, left, "the moved offset must draw the second triangle");
        assert_eq!(&right[(4 * 8 + 1) * 4..][..4], &[0, 0, 0, 255], "left half stays blank");
        assert_ne!(&right[(4 * 8 + 6) * 4..][..4], &[0, 0, 0, 255], "right half paints");
    }

    /// A cached dense dedup mapping keeps its nonzero minimum index across repeat draws.
    #[test]
    fn dedup_cache_hit_reuses_nonzero_min_index() {
        let mut ctx = make_context(8, 8, GlApi::WebGl2, true, true, 1_000_000);
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut bytes = Vec::new();
        for _ in 0..100 {
            for value in [10.0f32, 10.0] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0, 3.0, 3.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        let ibo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
        let mut indices = Vec::new();
        for _ in 0..6 {
            indices.extend_from_slice(&[100u32, 101, 102, 100, 102, 103]);
        }
        upload_short_indices(&mut ctx, &indices);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let first_gen = ctx.dedup_gen;
        assert!(ctx.dedup_cache_valid, "dense dedup input must be cached");
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.dedup_gen, first_gen, "repeat indices reuse the cached mapping");
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255], "cached min index is kept");
    }

    /// Repeat indexed draws reuse the dense dedup mapping; changed indices rebuild it.
    #[test]
    fn dedup_cache_reuses_repeat_indexed_draws_and_invalidates_on_index_change() {
        // Budget below the clip-cache floor, so every draw reaches the dedup builder.
        let mut ctx = make_context(8, 8, GlApi::WebGl2, true, true, 1_000_000);
        let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let verts = [
            [-1.0f32, -1.0, 0.0, 1.0],
            [1.0, -1.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [-1.0, 1.0, 0.0, 1.0],
        ];
        upload_clip_verts(&mut ctx, &verts);
        ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
        ctx.enable_vertex_attrib_array(0);
        let ibo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
        let indices: Vec<u32> = (0..36).map(|i| (i % 4) as u32).collect();
        upload_short_indices(&mut ctx, &indices);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let first_gen = ctx.dedup_gen;
        let first_matches = ctx.index_matches;
        assert!(ctx.dedup_cache_valid, "dense dedup input must be cached");
        assert!(ctx.dedup_cache_key.is_some(), "keyed draw must cache the input identity");
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
        ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
        assert_eq!(
            ctx.dedup_gen, first_gen,
            "repeat indices must reuse the cached remap"
        );
        assert_eq!(
            ctx.index_matches, first_matches,
            "a keyed repeat draw must skip comparing index bytes"
        );
        let changed: Vec<u32> = (0..36).map(|i| ((i + 1) % 4) as u32).collect();
        let bytes: Vec<u8> =
            changed.iter().flat_map(|index| (*index as u16).to_le_bytes()).collect();
        ctx.buffer_sub_data(constants::ELEMENT_ARRAY_BUFFER, 0, &bytes);
        ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_ne!(
            ctx.dedup_gen, first_gen,
            "changed indices must rebuild the remap"
        );
        assert!(
            ctx.index_matches > first_matches,
            "a buffer write must recheck the cached indices"
        );
    }

    /// Repeated element draws reuse the staged decoded indices until the scratch or buffer changes.
    #[test]
    fn repeated_element_draw_reuses_decoded_indices() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut verts = Vec::new();
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
            verts.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(0);
        let ebo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
        let mut index_bytes = Vec::new();
        for index in 0..3u16 {
            index_bytes.extend_from_slice(&index.to_le_bytes());
        }
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.index_decodes, 1);
        assert!(ctx.index_scratch_source.is_some());
        let pixels = ctx.read_pixels(0, 0, 8, 8);
        ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.index_decodes, 1, "repeat draw must reuse the staged indices");
        assert_eq!(ctx.read_pixels(0, 0, 8, 8), pixels);

        // A sequential draw rewrites the shared scratch, so the next element draw decodes again.
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert!(ctx.index_scratch_source.is_none());
        ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
        assert_eq!(
            ctx.index_decodes, 2,
            "a sequential draw must invalidate the staged decode"
        );
        // A buffer write invalidates the staged source even when the bytes are unchanged.
        ctx.buffer_sub_data(constants::ELEMENT_ARRAY_BUFFER, 0, &index_bytes);
        ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.index_decodes, 3, "a buffer write must invalidate the staged decode");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    /// A cached attribute layout refreshes buffer slices and rebuilds after pointer changes.
    #[test]
    fn cached_attribute_layout_refreshes_slices_and_rebuilds_on_pointer_change() {
        let mut ctx = context(GlApi::WebGl1);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let interleaved = |first: [f32; 6], second: [f32; 6]| -> Vec<u8> {
            let mut bytes = Vec::new();
            for values in [first, second] {
                for pair in values.chunks_exact(2) {
                    bytes.extend_from_slice(&pair[0].to_le_bytes());
                    bytes.extend_from_slice(&pair[1].to_le_bytes());
                    bytes.extend_from_slice(&0.0f32.to_le_bytes());
                    bytes.extend_from_slice(&0.0f32.to_le_bytes());
                }
            }
            bytes
        };
        let offscreen = [-3.0f32, -3.0, -3.0, -3.0, -3.0, -3.0];
        let covering = [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0];
        ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved(offscreen, covering));
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 16, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255]);
        let first_layout = ctx.resolved_attribs_key.expect("resolved layout cached");
        assert_eq!(ctx.attribute_layout_key, Some(first_layout));

        // A pointer change moves attribute 0 to the covering triangle and rebuilds the layout.
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 16, 48);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        let second_layout = ctx.resolved_attribs_key.expect("resolved layout cached");
        assert_ne!(second_layout, first_layout, "a pointer change must rebuild the layout");

        // Same layout, new buffer contents: the cached layout must read the new slices.
        ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved(offscreen, offscreen));
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.resolved_attribs_key, Some(second_layout));
        assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255]);
        ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved(offscreen, covering));
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    }

    /// Repeated textured draws resolve the current texture binding on each draw.
    #[test]
    fn repeated_textured_draws_use_current_bound_textures() {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_tex;\n\
             void main(){gl_FragColor=texture2D(u_tex,v_uv);}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        let location = ctx.get_uniform_location(prog, "u_tex");
        ctx.active_texture(constants::TEXTURE0);
        ctx.uniform1i(location, 0);
        let red = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, red);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[255u8, 0, 0, 255].repeat(4)),
        );
        let blue = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, blue);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[0u8, 0, 255, 255].repeat(4)),
        );
        ctx.bind_texture(constants::TEXTURE_2D, red);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
        ctx.bind_texture(constants::TEXTURE_2D, blue);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 255, 255]);
    }

    /// The SIMD slice encoder matches `f32_to_f16` on edges, subnormals and rounding ties.
    #[test]
    fn f32_to_f16_simd_matches_scalar_on_edge_and_tie_values() {
        let mut values: Vec<f32> = vec![
            0.0,
            -0.0,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            f32::from_bits(0x3880_0000),
            f32::from_bits(0x3880_0001),
            f32::from_bits(0x477f_efff),
            f32::from_bits(0x477f_f000),
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        for bits in [
            0x0000_1000u32,
            0x0000_1001,
            0x0000_2000,
            0x007f_f000,
            0x007f_ffff,
            0x0080_0000,
            0x3300_0000,
            0x3300_1000,
            0x3300_1001,
            0x3300_2000,
        ] {
            values.push(f32::from_bits(bits));
            values.push(f32::from_bits(bits | 0x8000_0000));
        }
        for half in 0u32..=0xffff {
            let value = crate::texture::f16_to_f32(half as u16);
            values.push(value);
            values.push(-value);
        }
        for exponent in 0u32..=30 {
            for mantissa in [0x0000u32, 0x0fff, 0x1000, 0x1001, 0x1fff] {
                let bits = ((exponent + 112) << 23) | mantissa;
                values.push(f32::from_bits(bits));
                values.push(f32::from_bits(bits | 0x8000_0000));
            }
        }
        for pad in 0..4 {
            let mut sample = values.clone();
            sample.extend(core::iter::repeat(0.5f32).take(pad));
            let mut out = vec![0u8; sample.len() * 2];
            f32_to_f16_slice(&sample, &mut out);
            for (index, &value) in sample.iter().enumerate() {
                let got = u16::from_le_bytes([out[index * 2], out[index * 2 + 1]]);
                let want = crate::texture::f32_to_f16(value);
                assert_eq!(got, want, "bits {:#010x} pad {pad}", value.to_bits());
            }
        }
    }

    /// The SIMD slice decoder matches `f16_to_f32` for every half bit pattern.
    #[test]
    fn f16_to_f32_simd_matches_scalar_for_all_65536_patterns() {
        let patterns: Vec<u16> = (0u32..=0xffff).map(|value| value as u16).collect();
        for pad in 0..4 {
            let mut sample = patterns.clone();
            sample.extend(core::iter::repeat(0x3c00u16).take(pad));
            let mut out = vec![0.0f32; sample.len()];
            f16_to_f32_slice(&sample, &mut out);
            for (index, &bits) in sample.iter().enumerate() {
                let want = crate::texture::f16_to_f32(bits);
                assert_eq!(out[index].to_bits(), want.to_bits(), "half {bits:#06x} pad {pad}");
            }
        }
    }

    fn half_float_fbo(ctx: &mut GlContext) -> (u32, u32) {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA16F,
            8,
            8,
            constants::RGBA,
            constants::HALF_FLOAT,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        (tex, fbo)
    }

    /// Evicted FBOs skip hydration for a full clear, but a scissored clear hydrates first.
    #[test]
    fn evicted_fbo_clear_skips_full_hydration_and_keeps_scissored_pixels() {
        let mut ctx = context(GlApi::WebGl2);
        let (_, fbo) = half_float_fbo(&mut ctx);
        assert_eq!(ctx.fbo_hydrate_copies, 0, "zeroed texture attachment needs no hydration");
        let blue = solid_program(&mut ctx, 0.0, 0.0, 1.0, 1.0);
        ctx.use_program(blue);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);
        ctx.evict_inactive_fbo_targets(None);
        assert!(ctx.framebuffers.get(&fbo).expect("fbo").target_evicted);

        // A full clear overwrites the whole plane, so hydration copies are retired.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        let before = ctx.fbo_hydrate_copies;
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(ctx.fbo_hydrate_copies, before, "full clear must skip hydration");
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // Negative control: a scissored clear keeps the old pixels, so hydration must run.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.use_program(blue);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);
        ctx.evict_inactive_fbo_targets(None);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        let before = ctx.fbo_hydrate_copies;
        ctx.enable(constants::SCISSOR_TEST);
        ctx.scissor(2, 2, 2, 2);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.disable(constants::SCISSOR_TEST);
        assert_eq!(ctx.fbo_hydrate_copies, before + 1, "scissored clear hydrates the plane");
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 255, 255]);
        assert_eq!(ctx.read_pixels(2, 2, 1, 1), vec![255, 0, 0, 255]);
    }

    /// Unrelated texture edits and re-attaches skip refresh; attached edits and shared FBOs reload.
    #[test]
    fn fbo_refresh_skips_unrelated_edits_and_reloads_external_mutations() {
        let mut ctx = context(GlApi::WebGl2);
        let (tex, fbo) = half_float_fbo(&mut ctx);
        let blue = solid_program(&mut ctx, 0.0, 0.0, 1.0, 1.0);
        ctx.use_program(blue);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);

        // Re-attaching the same image and editing another level retire the refresh copy.
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        let before = ctx.fbo_hydrate_copies;
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(ctx.fbo_hydrate_copies, before, "same attachment must not refresh");
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            1,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.fbo_hydrate_copies, before, "unrelated level edit must not refresh");

        // Negative control: texSubImage2D on the attached level forces a refresh.
        let green = [0u8, 0, 0, 60, 0, 0, 0, 60].repeat(4);
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            2,
            2,
            constants::RGBA,
            constants::HALF_FLOAT,
            &green,
        );
        assert_eq!(ctx.fbo_hydrate_copies, before + 1, "attached texSubImage2D refreshes");
        let pixels = ctx.read_pixels_typed(0, 0, 8, 8, constants::RGBA, constants::FLOAT);
        let floats: Vec<[f32; 4]> = pixels
            .chunks_exact(16)
            .map(|c| {
                [
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                    f32::from_le_bytes([c[8], c[9], c[10], c[11]]),
                    f32::from_le_bytes([c[12], c[13], c[14], c[15]]),
                ]
            })
            .collect();
        assert!(
            floats.iter().any(|p| *p == [0.0, 1.0, 0.0, 1.0]),
            "refreshed target must pick up the sub-image"
        );

        // A second FBO sharing the texture marks the first stale on sync.
        let shared = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, shared);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        let green_prog = solid_program(&mut ctx, 0.0, 1.0, 0.0, 1.0);
        ctx.use_program(green_prog);
        covering_triangle(&mut ctx);
        ctx.clear_color(0.0, 1.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(shared);
        assert!(
            ctx.framebuffers.get(&fbo).expect("fbo").attachments_stale,
            "shared texture write must mark the other FBO stale"
        );
        let before = ctx.fbo_hydrate_copies;
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 255, 0, 255]);
        assert!(
            ctx.fbo_hydrate_copies > before,
            "stale FBO must hydrate the shared pixels"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

}
