// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shader bytecode IR, reflection metadata, and stage contracts shared by compiler, optimizer, VM,
//! rasterizer, and GL state machine.

use core::mem::size_of;

use crate::math::Lane4;
use crate::shader::vm::fast_op::{FastOp, Tag};

/// Maximum mask-stack depth in the VM (base mask + 63 nested control-flow levels).
pub const MASK_STACK_DEPTH: usize = 64;

/// Maximum scalar varying slots between vertex and fragment stages (16 vec4s = 64 floats).
pub const MAX_VARYING_SLOTS: usize = 64;

/// Maximum scalar attribute input slots in vertex shaders (16 vec4 attributes = 64 floats).
pub const MAX_ATTRIB_SLOTS: usize = 64;

/// Maximum color attachment outputs for MRT (`drawBuffers`, 4 vec4s = 16 floats).
pub const MAX_MRT_OUTPUTS: usize = 4;

/// Maximum texture sampler bindings per program.
pub const MAX_SAMPLERS: usize = 16;

/// Total fragment output vec4 slots: `MAX_MRT_OUTPUTS` color slots plus one for `gl_FragDepth`.
pub const MAX_OUTS: usize = MAX_MRT_OUTPUTS + 1;

/// Builtin invariance bits tracked for ESSL 1.00 §4.6.4 link checks.
pub mod invariant_builtin {
    pub const POSITION: u8 = 1 << 0;
    pub const POINT_SIZE: u8 = 1 << 1;
    pub const FRAG_COORD: u8 = 1 << 2;
    pub const POINT_COORD: u8 = 1 << 3;
}

/// Builtin input IDs for `Op::LoadBuiltin`.
pub mod builtin_id {
    pub const FRAG_COORD_X: u8 = 0;
    pub const FRAG_COORD_Y: u8 = 1;
    pub const FRAG_COORD_Z: u8 = 2;
    pub const FRAG_COORD_W: u8 = 3;
    pub const FRONT_FACING: u8 = 4;
    pub const POINT_COORD_X: u8 = 5;
    pub const POINT_COORD_Y: u8 = 6;
    pub const VERTEX_ID: u8 = 7;
    pub const INSTANCE_ID: u8 = 8;
}

/// Vertex output slot conventions for `Op::StoreOutput`.
pub mod vert_out {
    /// `gl_Position` occupies slots 0..4 (`x, y, z, w`).
    pub const POSITION: u16 = 0;
    /// `gl_PointSize` occupies slot 4.
    pub const POINT_SIZE: u16 = 4;
    /// User varyings start at slot 5.
    pub const VARYING_BASE: u16 = 5;
}

/// Fragment output slot conventions for `Op::StoreOutput`.
pub mod frag_out {
    /// Color slots stay `0..4 * MAX_MRT_OUTPUTS`; `gl_FragDepth` occupies slot 16.
    pub const DEPTH: u16 = (super::MAX_MRT_OUTPUTS * 4) as u16;
}

/// Shader pipeline stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

/// WebGL API version governing accepted GLSL ES dialects and builtins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GlApi {
    WebGl1,
    WebGl2,
}

/// GLSL / WebGL reflection type for attributes, uniforms, and varyings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GlType {
    Float,
    Vec2,
    Vec3,
    Vec4,
    Int,
    IVec2,
    IVec3,
    IVec4,
    UInt,
    UVec2,
    UVec3,
    UVec4,
    Bool,
    BVec2,
    BVec3,
    BVec4,
    Mat2,
    Mat3,
    Mat4,
    Mat2x3,
    Mat2x4,
    Mat3x2,
    Mat3x4,
    Mat4x2,
    Mat4x3,
    Sampler2D,
    SamplerCube,
    Sampler2DArray,
    Sampler3D,
    Sampler2DShadow,
    SamplerCubeShadow,
    Sampler2DArrayShadow,
    ISampler2D,
    USampler2D,
    ISampler2DArray,
    USampler2DArray,
    ISampler3D,
    USampler3D,
    ISamplerCube,
    USamplerCube,
}

impl GlType {
    /// Number of `f32` scalar slots occupied by one value of this type.
    pub const fn scalar_count(self) -> usize {
        match self {
            Self::Float
            | Self::Int
            | Self::UInt
            | Self::Bool
            | Self::Sampler2D
            | Self::SamplerCube
            | Self::Sampler2DArray
            | Self::Sampler3D
            | Self::Sampler2DShadow
            | Self::SamplerCubeShadow
            | Self::Sampler2DArrayShadow
            | Self::ISampler2D
            | Self::USampler2D
            | Self::ISampler2DArray
            | Self::USampler2DArray
            | Self::ISampler3D
            | Self::USampler3D
            | Self::ISamplerCube
            | Self::USamplerCube => 1,
            Self::Vec2 | Self::IVec2 | Self::UVec2 | Self::BVec2 => 2,
            Self::Vec3 | Self::IVec3 | Self::UVec3 | Self::BVec3 => 3,
            Self::Vec4 | Self::IVec4 | Self::UVec4 | Self::BVec4 | Self::Mat2 => 4,
            Self::Mat2x3 | Self::Mat3x2 => 6,
            Self::Mat2x4 | Self::Mat4x2 => 8,
            Self::Mat3 => 9,
            Self::Mat3x4 | Self::Mat4x3 => 12,
            Self::Mat4 => 16,
        }
    }

    /// True for every opaque texture type, which binds a texture unit instead of scalars.
    pub const fn is_sampler(&self) -> bool {
        matches!(
            self,
            Self::Sampler2D
                | Self::SamplerCube
                | Self::Sampler2DArray
                | Self::Sampler3D
                | Self::Sampler2DShadow
                | Self::SamplerCubeShadow
                | Self::Sampler2DArrayShadow
                | Self::ISampler2D
                | Self::USampler2D
                | Self::ISampler2DArray
                | Self::USampler2DArray
                | Self::ISampler3D
                | Self::USampler3D
                | Self::ISamplerCube
                | Self::USamplerCube
        )
    }

    /// Standard WebGL enum code (`GL_FLOAT`, `GL_FLOAT_VEC4`, etc.).
    pub const fn gl_enum(self) -> u32 {
        match self {
            Self::Float => 0x1406,
            Self::Vec2 => 0x8B50,
            Self::Vec3 => 0x8B51,
            Self::Vec4 => 0x8B52,
            Self::Int => 0x1404,
            Self::IVec2 => 0x8B53,
            Self::IVec3 => 0x8B54,
            Self::IVec4 => 0x8B55,
            Self::UInt => 0x1405,
            Self::UVec2 => 0x8DC6,
            Self::UVec3 => 0x8DC7,
            Self::UVec4 => 0x8DC8,
            Self::Bool => 0x8B56,
            Self::BVec2 => 0x8B57,
            Self::BVec3 => 0x8B58,
            Self::BVec4 => 0x8B59,
            Self::Mat2 => 0x8B5A,
            Self::Mat3 => 0x8B5B,
            Self::Mat4 => 0x8B5C,
            Self::Mat2x3 => 0x8B65,
            Self::Mat2x4 => 0x8B66,
            Self::Mat3x2 => 0x8B67,
            Self::Mat3x4 => 0x8B68,
            Self::Mat4x2 => 0x8B69,
            Self::Mat4x3 => 0x8B6A,
            Self::Sampler2D => 0x8B5E,
            Self::SamplerCube => 0x8B60,
            Self::Sampler2DArray => 0x8DC1,
            Self::Sampler3D => 0x8B5F,
            Self::Sampler2DShadow => 0x8B62,
            Self::SamplerCubeShadow => 0x8DC5,
            Self::Sampler2DArrayShadow => 0x8DC4,
            Self::ISampler2D => 0x8DCA,
            Self::USampler2D => 0x8DD2,
            Self::ISampler2DArray => 0x8DCF,
            Self::USampler2DArray => 0x8DD7,
            Self::ISampler3D => 0x8DCB,
            Self::USampler3D => 0x8DD3,
            Self::ISamplerCube => 0x8DCC,
            Self::USamplerCube => 0x8DD4,
        }
    }
}

/// Reflected vertex attribute declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttribDesc {
    pub name: String,
    pub location: Option<u32>,
    pub ty: GlType,
    /// Scalar input slot (`location * 4`) assigned during compile/link.
    pub slot_start: u16,
    /// True when the shader source reads the attribute outside its declaration.
    pub active: bool,
}

/// A GLSL precision qualifier. Booleans and structs have no precision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    Lowp,
    Mediump,
    Highp,
}

/// Reflected uniform declaration (including flattened struct fields and uniform arrays).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UniformDesc {
    pub name: String,
    pub ty: GlType,
    /// Array length (`1` for non-arrays).
    pub array_len: u32,
    /// True when the declaration wrote `[N]`, even for `N == 1`, so reflection reports `name[0]`.
    pub is_array: bool,
    /// Starting index in the flat `f32` uniform buffer (or texture-unit table for samplers).
    pub offset: u16,
    /// Sampler slot index (`0..MAX_SAMPLERS`) when `ty.is_sampler()`.
    pub sampler_slot: Option<u8>,
    /// Optional uniform block name (UBO).
    pub block_name: Option<String>,
    /// std140 element stride in `f32` slots for a block array; `0` means packed `scalar_count()`.
    pub array_stride: u16,
    /// std140 matrix vector stride in bytes (`16` for std140 matrices, `0` otherwise).
    pub matrix_stride: u32,
    /// True when a std140 matrix member is stored row-major.
    pub is_row_major: bool,
    /// Padded std140 byte size of the owning uniform block (`0` outside blocks).
    pub block_data_size: u32,
    /// True for a member of a `std140` uniform block, whose matrix columns are also strided.
    pub is_std140: bool,
    /// Resolved precision; `None` for boolean or struct uniforms.
    pub precision: Option<Precision>,
}

/// Reflected fragment color output declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FragOutputDesc {
    pub name: String,
    /// Base color location; element `k` of an array writes to `location + k`.
    pub location: u32,
    pub ty: GlType,
    /// Array length (`1` for non-arrays).
    pub array_len: u32,
    /// True when the declaration wrote `[N]`, even for `N == 1`.
    pub is_array: bool,
}

/// Reflected varying (vertex output / fragment input).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaryingDesc {
    pub name: String,
    pub location: Option<u32>,
    pub ty: GlType,
    /// Array length (`1` for non-arrays).
    pub array_len: u32,
    pub flat: bool,
    /// True when this varying was declared or marked `invariant`.
    pub is_invariant: bool,
    /// Scalar varying slot index (`0..MAX_VARYING_SLOTS`).
    pub slot_start: u16,
    /// Canonical struct type signature for a struct varying, compared across stages.
    pub struct_sig: Option<String>,
    /// Total scalar slots this varying occupies (including struct fields and arrays).
    pub scalar_count: u16,
    /// True when the shader source reads or writes the varying outside its declaration.
    pub active: bool,
}

/// Recognized trivial fragment shader patterns that the rasterizer can fast-path without the VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrivialFragment {
    /// Writes a constant RGBA color directly.
    ConstantColor([u32; 4]),
    /// Copies a `vec4` uniform starting at `uniform_offset`.
    UniformColor { uniform_offset: u16 },
    /// Copies a `vec4` interpolated varying starting at `varying_slot`.
    VaryingColor { varying_slot: u16 },
    /// Samples `sampler_slot` with `vec2` varying at `uv_varying_slot`.
    Sampled2D {
        sampler_slot: u8,
        uv_varying_slot: u16,
    },
}

/// Optional per-stage struct and uniform-block signatures checked during program linking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkSignatures {
    /// Top-level struct uniform names paired with their canonical struct type signatures.
    pub uniform_structs: Vec<(String, String)>,
    /// Uniform block names paired with member and layout signatures for linking.
    pub uniform_blocks: Vec<(String, String)>,
}

/// Reflection info emitted alongside a compiled shader.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShaderReflection {
    pub attributes: Vec<AttribDesc>,
    pub uniforms: Vec<UniformDesc>,
    pub varyings: Vec<VaryingDesc>,
    /// Fragment color outputs with their base locations and array lengths.
    pub color_outputs: Vec<FragOutputDesc>,
    /// Boxed link-only struct and uniform-block signatures; `None` when empty or compacted.
    pub link_sigs: Option<Box<LinkSignatures>>,
    /// Total number of `f32` uniform slots referenced by this stage.
    pub uniform_f32_count: u16,
    /// Total sampler slots referenced (`0..=MAX_SAMPLERS`).
    pub sampler_count: u8,
    /// True if the fragment shader executes `discard`.
    pub uses_discard: bool,
    /// Number of color outputs written (`1..=MAX_MRT_OUTPUTS`).
    pub color_output_count: u8,
    /// Optional recognized trivial fragment pattern.
    pub trivial: Option<TrivialFragment>,
    /// Bitmask of `builtin_id::*` loaded by this stage (`1 << id`).
    pub builtin_mask: u16,
    /// True when the fragment body reads 2x2 quad neighbours: the screen-space derivatives and
    /// the implicit-LOD texture lookups. The rasterizer batches line fragments only when this is
    /// false, and `compact_for_program` keeps it after `ops` is lowered away.
    pub needs_quad_neighbours: bool,
    /// True when the fragment shader writes `gl_FragDepth` / `gl_FragDepthEXT`.
    pub writes_frag_depth: bool,
    /// GLSL ES language version the stage was compiled as (`100` or `300`).
    pub glsl_version: u16,
    /// Builtin invariance bits (`invariant_builtin::*`) declared or pragma-set in this stage.
    pub invariant_builtins: u8,
    /// Varying input slot pair `(u_slot, v_slot)` when every implicit-LOD sample in this fragment
    /// shader is a `Sample2D` reading those exact varying slots with no control flow or other
    /// derivative/sampler ops. Lets tight 2x2 VRS compute analytic LOD without 4x4 helper lanes.
    pub vrs_uv_slots: Option<(u16, u16)>,
}

/// True when `ops` reads 2x2 quad neighbours: `dFdx`/`dFdy`/`fwidth` and the implicit-LOD
/// `texture2D`/`textureCube` lookups, which derive their LOD from neighbouring lanes.
pub fn needs_quad_neighbours(ops: &[Op]) -> bool {
    uses_explicit_derivatives(ops) || uses_implicit_lod(ops)
}

/// True when `ops` reads neighbouring lanes through `dFdx`/`dFdy`/`fwidth`, which a
/// quad-centre sample cannot reproduce at any lane spacing.
pub fn uses_explicit_derivatives(ops: &[Op]) -> bool {
    ops.iter()
        .any(|op| matches!(op, Op::DfDx { .. } | Op::DfDy { .. } | Op::Fwidth { .. }))
}

/// True when `ops` derives a texture LOD from neighbouring lanes: the implicit-LOD lookups.
pub fn uses_implicit_lod(ops: &[Op]) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            Op::Sample2D { .. }
                | Op::SampleCube { .. }
                | Op::Sample2DArray { .. }
                | Op::Sample3D { .. }
                | Op::Sample2DShadow { .. }
                | Op::SampleCubeShadow { .. }
                | Op::Sample2DArrayShadow { .. }
        )
    })
}

/// Comparison operator shared by fused control-flow ops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

/// Elementwise binary op shared by `VecBin` and `VecBinS` (2..=4 contiguous lanes). `VecBin`
/// reads `(a, b)` and `VecBinS` reads `(a, s)`; for `Step`/`StepR` the operand named first is
/// always `edge` and the second is always `x`, matching GLSL `step(edge, x)`. `SubR`/`DivR`
/// apply the shared scalar first, so `s - x` and `s / x` pack with the scalar on the left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VecBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    /// `b >= a ? 1.0 : 0.0`, i.e. `step(edge = a, x = b)`.
    Step,
    /// `a >= b ? 1.0 : 0.0`, i.e. `step(edge = b, x = a)`, for `VecBinS { a: x, s: edge }`.
    StepR,
    /// `b - a`, for `VecBinS { a: x, s: splat }` lowering `splat - x`.
    SubR,
    /// `b / a`, for `VecBinS { a: x, s: splat }` lowering `splat / x`.
    DivR,
}

/// Elementwise unary op shared by `VecUn` (2..=4 contiguous lanes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VecUnOp {
    Neg,
    Abs,
    Sqrt,
    Floor,
    Fract,
    Exp,
    Exp2,
    Sin,
    Cos,
}

/// Elementwise 32-bit signed/unsigned integer op over raw lane bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum IntBinOp {
    Add,
    Sub,
    Mul,
    DivS,
    DivU,
    RemS,
    RemU,
    MinS,
    MaxS,
    MinU,
    MaxU,
    Eq,
    Ne,
    LtS,
    LeS,
    GtS,
    GeS,
    LtU,
    LeU,
    GtU,
    GeU,
}

/// Unary 32-bit integer op, integer/float conversion, or boolean canonicalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum IntUnOp {
    Neg,
    AbsS,
    SignS,
    BitNot,
    IntToFloat,
    UintToFloat,
    FloatToInt,
    FloatToUint,
    IntToBool,
    BoolToInt,
}

/// Bitwise integer op over float-encoded integer lanes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BitOp {
    And,
    Or,
    Xor,
    Shl,
    /// Arithmetic right shift: the sign bit replicates into the vacated high bits.
    Shr,
    /// Logical right shift on an unsigned value: `(a as u32) >> (b & 31)`.
    UShr,
}

/// Bit reinterpretation between a `float` and an integer register, which holds a whole `f32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BitCast {
    /// `floatBitsToInt`: `f.to_bits() as i32 as f32`.
    FloatToInt,
    /// `floatBitsToUint`: `f.to_bits() as f32`.
    FloatToUint,
    /// `intBitsToFloat` / `uintBitsToFloat`: `f32::from_bits(bits as u32)`.
    ToFloat,
}

/// Whole-register bit intrinsic: the GLSL ES 3.00 `bitCount`/`findLSB`/`findMSB`/
/// `bitfieldReverse` family, applied to the 32 bits of one integer lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BitUnOp {
    /// Number of set bits (`bitCount`).
    BitCount,
    /// Index of the lowest set bit, `-1` for zero (`findLSB`).
    FindLsb,
    /// Index of the highest set bit (`findMSB`), `-1` for zero. Signed form: a negative
    /// operand reports the top zero bit.
    FindMsb,
    /// Index of the highest set bit of the 32-bit pattern (`findMSB` on a `uint`), `-1` for zero.
    FindMsbU,
    /// Reverses the 32 bit order (`bitfieldReverse`).
    BitfieldReverse,
}

/// One bytecode op executed across 16 SIMD lanes (4 x 2x2 quads or 16 vertices).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Load stage builtin (`builtin_id::*`).
    LoadBuiltin {
        dst: u16,
        id: u8,
    },
    /// Load stage input slot (vertex attribute scalar or interpolated fragment varying scalar).
    LoadInput {
        dst: u16,
        slot: u16,
    },
    /// Store stage output slot (vertex `gl_Position`/varying or fragment MRT output).
    StoreOutput {
        slot: u16,
        src: u16,
    },
    /// Load `count` (2..=4) contiguous input slots into `dst..dst + count`; same as the scalar
    /// `LoadInput` run it replaces, packed so one dispatch covers a vec2/vec3/vec4.
    VecLoadInput {
        dst: u16,
        slot: u16,
        count: u8,
    },
    /// Store `src..src + count` into `slot..slot + count`, preserving `StoreOutput` lane masking.
    VecStoreOutput {
        src: u16,
        slot: u16,
        count: u8,
    },
    /// Dynamic uniform array load: `dst = uniforms[base + clamp(floor(idx), 0, len-1) * stride]`.
    LoadUniformIndexed {
        dst: u16,
        base: u16,
        idx: u16,
        stride: u8,
        len: u16,
    },
    /// Dynamic local array load from consecutive registers `base..base + len * stride`.
    LoadRegIndexed {
        dst: u16,
        base: u16,
        idx: u16,
        stride: u8,
        len: u16,
    },
    /// Dynamic local array store (masked by active lanes).
    StoreRegIndexed {
        base: u16,
        idx: u16,
        stride: u8,
        len: u16,
        src: u16,
    },
    /// Splats the bit pattern at `const_pool[idx]`, rematerializing a constant the allocator
    /// could not keep pinned across the body.
    LoadConst {
        dst: u16,
        idx: u16,
    },

    // Core scalar ALU
    Mov {
        dst: u16,
        src: u16,
    },
    Add {
        dst: u16,
        a: u16,
        b: u16,
    },
    Sub {
        dst: u16,
        a: u16,
        b: u16,
    },
    Mul {
        dst: u16,
        a: u16,
        b: u16,
    },
    MulAdd {
        dst: u16,
        a: u16,
        b: u16,
        c: u16,
    },
    Div {
        dst: u16,
        a: u16,
        b: u16,
    },
    /// Truncating integer/float remainder (`%`).
    Mod {
        dst: u16,
        a: u16,
        b: u16,
    },
    /// GLSL `mod(a, b) = a - b * floor(a / b)`.
    FloorMod {
        dst: u16,
        a: u16,
        b: u16,
    },
    Neg {
        dst: u16,
        src: u16,
    },
    BitBin {
        op: BitOp,
        dst: u16,
        a: u16,
        b: u16,
    },
    /// Raw 32-bit integer binary ALU over lane bit patterns.
    IntBin {
        dst: u16,
        op: IntBinOp,
        a: u16,
        b: u16,
    },
    /// Raw 32-bit integer unary ALU and float conversion.
    IntUn {
        dst: u16,
        op: IntUnOp,
        src: u16,
    },
    /// Reinterprets the bits of `src` between `float` and integer lanes.
    BitCast {
        dst: u16,
        src: u16,
        kind: BitCast,
    },

    // Compound vector ops (1 dispatch for 2..=4 contiguous registers)
    Dot3 {
        dst: u16,
        a: u16,
        b: u16,
    },
    /// Directional-search reduction over `count` contiguous candidate vec3s at `base`:
    /// `(dst.xyz, score)` seeds the running best, then each candidate is dotted against `dir`.
    /// `score == u16::MAX` self-seeds from `base` (the seed vec3 sits at `base..base + 3`) and
    /// runs `1..count` over the remaining candidates.
    ArgDot3 {
        dst: u16,
        dir: u16,
        base: u16,
        score: u16,
        count: u8,
        cmp: CmpOp,
    },
    /// `dst = min`/`max` over `dot(dir, base + 3 * i)` for `i in 0..count` (`is_min` picks min).
    ReduceDot3 {
        dst: u16,
        dir: u16,
        base: u16,
        count: u8,
        is_min: bool,
    },
    Cross3 {
        dst: u16,
        a: u16,
        b: u16,
    },
    Norm3 {
        dst: u16,
        src: u16,
    },
    /// GLSL `smoothstep(e0, e1, x)` over `count` contiguous output lanes. `flags` bit 0/1/2
    /// marks a broadcast `e0`/`e1`/`x` that reads one register for every lane. Kept as one op so
    /// the whole `t = clamp((x - e0) / (e1 - e0), 0, 1); t * t * (3 - 2t)` chain stays in
    /// registers instead of round-tripping nine ops through the register file.
    Smoothstep {
        dst: u16,
        x: u16,
        e0: u16,
        e1: u16,
        count: u8,
        flags: u8,
    },
    /// GLSL `reflect(i, n)` for two contiguous vec3s: `i - 2 * dot(n, i) * n`.
    Reflect3 {
        dst: u16,
        i: u16,
        n: u16,
    },
    VecMov {
        count: u8,
        dst: u16,
        src: u16,
    },
    VecMaskedMov {
        count: u8,
        dst: u16,
        src: u16,
    },
    VecBin {
        op: VecBinOp,
        count: u8,
        dst: u16,
        a: u16,
        b: u16,
    },
    VecBinS {
        op: VecBinOp,
        count: u8,
        dst: u16,
        a: u16,
        s: u16,
    },
    VecUn {
        op: VecUnOp,
        count: u8,
        dst: u16,
        src: u16,
    },
    VecFmaddS {
        count: u8,
        dst: u16,
        a: u16,
        s: u16,
        c: u16,
    },
    VecMaskedFmaddS {
        count: u8,
        dst: u16,
        a: u16,
        s: u16,
        c: u16,
    },
    VecFmadd {
        count: u8,
        dst: u16,
        a: u16,
        b: u16,
        c: u16,
    },
    VecFmsubS {
        count: u8,
        dst: u16,
        a: u16,
        s: u16,
        c: u16,
    },
    VecSelect {
        count: u8,
        dst: u16,
        cond: u16,
        t: u16,
        f: u16,
    },

    // Comparisons & boolean lane masks
    Lt {
        dst: u16,
        a: u16,
        b: u16,
    },
    Le {
        dst: u16,
        a: u16,
        b: u16,
    },
    Gt {
        dst: u16,
        a: u16,
        b: u16,
    },
    Ge {
        dst: u16,
        a: u16,
        b: u16,
    },
    Eq {
        dst: u16,
        a: u16,
        b: u16,
    },
    Ne {
        dst: u16,
        a: u16,
        b: u16,
    },
    /// GLSL `step(edge, x)`: `x >= edge ? 1.0 : 0.0` (NaN edge yields `0.0`, as `Ge` does).
    Step {
        dst: u16,
        edge: u16,
        x: u16,
    },
    And {
        dst: u16,
        a: u16,
        b: u16,
    },
    Or {
        dst: u16,
        a: u16,
        b: u16,
    },
    Not {
        dst: u16,
        src: u16,
    },
    Select {
        dst: u16,
        cond: u16,
        t: u16,
        f: u16,
    },

    // Unary & binary math
    Sin {
        dst: u16,
        src: u16,
    },
    Cos {
        dst: u16,
        src: u16,
    },
    SinCos {
        dst_sin: u16,
        dst_cos: u16,
        src: u16,
    },
    Tan {
        dst: u16,
        src: u16,
    },
    Asin {
        dst: u16,
        src: u16,
    },
    Acos {
        dst: u16,
        src: u16,
    },
    Atan {
        dst: u16,
        src: u16,
    },
    Sinh {
        dst: u16,
        src: u16,
    },
    Cosh {
        dst: u16,
        src: u16,
    },
    Tanh {
        dst: u16,
        src: u16,
    },
    Sqrt {
        dst: u16,
        src: u16,
    },
    Rsqrt {
        dst: u16,
        src: u16,
    },
    Abs {
        dst: u16,
        src: u16,
    },
    Floor {
        dst: u16,
        src: u16,
    },
    Fract {
        dst: u16,
        src: u16,
    },
    Exp {
        dst: u16,
        src: u16,
    },
    Exp2 {
        dst: u16,
        src: u16,
    },
    Log {
        dst: u16,
        src: u16,
    },
    Log2 {
        dst: u16,
        src: u16,
    },
    Sign {
        dst: u16,
        src: u16,
    },
    Trunc {
        dst: u16,
        src: u16,
    },
    Ceil {
        dst: u16,
        src: u16,
    },
    Round {
        dst: u16,
        src: u16,
    },
    Min {
        dst: u16,
        a: u16,
        b: u16,
    },
    Max {
        dst: u16,
        a: u16,
        b: u16,
    },
    Clamp {
        dst: u16,
        x: u16,
        lo: u16,
        hi: u16,
    },
    Pow {
        dst: u16,
        a: u16,
        b: u16,
    },
    Atan2 {
        dst: u16,
        y: u16,
        x: u16,
    },

    // Screen-space 2x2 quad derivatives (exact in 4x(2x2) layout)
    DfDx {
        dst: u16,
        src: u16,
    },
    DfDy {
        dst: u16,
        src: u16,
    },
    Fwidth {
        dst: u16,
        src: u16,
    },

    // Texture sampling (writes 4 contiguous RGBA registers `dst..dst+4`)
    Sample2D {
        dst: u16,
        sampler: u8,
        u: u16,
        v: u16,
    },
    Sample2DLod {
        dst: u16,
        sampler: u8,
        u: u16,
        v: u16,
        lod: u16,
    },
    SampleCube {
        dst: u16,
        sampler: u8,
        x: u16,
        y: u16,
        z: u16,
    },
    TexelFetch2D {
        dst: u16,
        sampler: u8,
        x: u16,
        y: u16,
        lod: u16,
    },
    /// Writes `(width, height)` at mip `lod` into `dst..dst+2`.
    TextureSize2D {
        dst: u16,
        sampler: u8,
        lod: u16,
    },
    /// Cube lookup at an explicit LOD; `dir` is the 3 contiguous registers `x, y, z`.
    SampleCubeLod {
        dst: u16,
        sampler: u8,
        dir: u16,
        lod: u16,
    },
    /// Depth comparison against the 2D shadow map; writes the single scalar `dst`.
    Sample2DShadow {
        dst: u16,
        sampler: u8,
        u: u16,
        v: u16,
        ref_z: u16,
    },
    /// Depth comparison against a cube shadow map; `dir` is 3 contiguous registers `x, y, z`.
    SampleCubeShadow {
        dst: u16,
        sampler: u8,
        dir: u16,
        ref_z: u16,
    },
    /// Depth comparison against a 2D array shadow map (`uvl` holds `u, v, layer`).
    Sample2DArrayShadow {
        dst: u16,
        sampler: u8,
        uvl: u16,
        ref_z: u16,
    },
    Sample2DArray {
        dst: u16,
        sampler: u8,
        u: u16,
        v: u16,
        layer: u16,
    },
    /// 2D array lookup at an explicit LOD; `uvl` is the 3 contiguous registers `u, v, layer`.
    Sample2DArrayLod {
        dst: u16,
        sampler: u8,
        uvl: u16,
        lod: u16,
    },
    Sample3D {
        dst: u16,
        sampler: u8,
        u: u16,
        v: u16,
        w: u16,
    },
    /// 3D lookup at an explicit LOD; `uvw` is the 3 contiguous registers `u, v, w`.
    Sample3DLod {
        dst: u16,
        sampler: u8,
        uvw: u16,
        lod: u16,
    },
    /// 2D array texel fetch; `xyl` is the 3 contiguous registers `x, y, layer`.
    TexelFetch2DArray {
        dst: u16,
        sampler: u8,
        xyl: u16,
        lod: u16,
    },
    /// 3D texel fetch; `xyz` is the 3 contiguous registers `x, y, z`.
    TexelFetch3D {
        dst: u16,
        sampler: u8,
        xyz: u16,
        lod: u16,
    },
    /// Writes `(width, height, depth)` at mip `lod` into `dst..dst+3`.
    TextureSize3D {
        dst: u16,
        sampler: u8,
        lod: u16,
    },

    // Integer bit intrinsics
    /// One whole-register bit intrinsic over the 32 bits of `src`.
    BitUn {
        dst: u16,
        op: BitUnOp,
        src: u16,
    },
    /// `bitfieldExtract`: `bits` bits of `val` from `offset`, sign-extended when `signed`.
    BitfieldExtract {
        dst: u16,
        val: u16,
        offset: u16,
        bits: u16,
        signed: bool,
    },
    /// `bitfieldInsert`: `bits` bits of `insert` replace those of `base` at `offset`.
    BitfieldInsert {
        dst: u16,
        base: u16,
        insert: u16,
        offset: u16,
        bits: u16,
    },

    // Fused componentwise helpers
    /// `dst[k] = a[k] + (b[k] - a[k]) * t` over `count` contiguous registers.
    VecMixS {
        dst: u16,
        a: u16,
        b: u16,
        t: u16,
        count: u8,
    },
    /// `dst[k] = min(max(src[k], lo), hi)` over `count` contiguous registers.
    VecClampS {
        dst: u16,
        src: u16,
        lo: u16,
        hi: u16,
        count: u8,
    },
    /// Marks the next `len` ops as statically uniform; a no-op on the slow path.
    UniformSpan {
        len: u16,
    },

    // Structured control flow (16-wide lane masks)
    Jump {
        target: u32,
    },
    LoopPush {
        cond: u16,
        exit: u32,
    },
    LoopLt {
        a: u16,
        b: u16,
        exit: u32,
    },
    LoopLtAnd {
        a: u16,
        b: u16,
        flag: u16,
        exit: u32,
    },
    LoopEnd {
        target: u32,
    },
    MaskPush {
        cond: u16,
        skip: u32,
    },
    IfCmp {
        op: CmpOp,
        a: u16,
        b: u16,
        skip: u32,
    },
    MaskElse {
        skip: u32,
    },
    MaskPop,
    ExitIf {
        cond: u16,
        flag: u16,
        skip: u32,
    },
    ExitIfCmp {
        op: CmpOp,
        a: u16,
        b: u16,
        flag: u16,
        skip: u32,
    },
    EndIfExit {
        flag: u16,
        skip: u32,
    },

    // Masked stores & fragment termination
    MaskedMov {
        dst: u16,
        src: u16,
    },
    /// Clears the active lanes of `dst` where `cond` holds: `dst &= !(active & cond)`.
    MaskedClearIf {
        dst: u16,
        cond: u16,
    },
    MaskedAdd {
        dst: u16,
        a: u16,
        b: u16,
    },
    MaskedSub {
        dst: u16,
        a: u16,
        b: u16,
    },
    MaskedMul {
        dst: u16,
        a: u16,
        b: u16,
    },
    MaskedMulAdd {
        dst: u16,
        a: u16,
        b: u16,
        c: u16,
    },
    /// Retires active lanes as discarded (writes no color, depth, or stencil).
    Discard,
    /// Writes primary color output `src..src+4` for active lanes and retires them.
    ReturnVec4 {
        src: u16,
    },
}

/// Every op fits its 10-byte payload plus the discriminant in the 12-byte op budget.
const _: () = assert!(core::mem::size_of::<Op>() == 12);

/// Optimized, bounds-verified bytecode ready for the 16-wide SIMD VM.
#[derive(Clone, Debug)]
pub struct CompiledShader {
    /// Monotonic per-compilation id (`0` before optimization), keying VM caches per program.
    pub id: u64,
    pub stage: ShaderStage,
    /// Uniform-only ops hoisted out of the per-quad / per-vertex loop (executed once per draw).
    pub setup_ops: Vec<Op>,
    /// Per-invocation ops executed across 16 lanes.
    pub ops: Vec<Op>,
    pub num_regs: usize,
    pub const_inits: Vec<(u16, f32)>,
    pub uniform_inits: Vec<(u16, u16)>,
    /// Bit patterns `Op::LoadConst` rematerializes for constants the allocator cannot pin.
    pub const_pool: Vec<u32>,
    /// Self-contained 8-byte lowering of `ops`, set by `compact_for_program`; when present the VM
    /// runs it directly and `ops` is empty.
    pub fast_ops: Option<Box<[FastOp]>>,
    pub reflection: ShaderReflection,
}

impl CompiledShader {
    /// Op count of the stream the VM actually runs: the packed lowering when present.
    pub fn op_count(&self) -> usize {
        self.fast_ops
            .as_ref()
            .map_or(self.ops.len(), |fast| fast.len())
    }

    /// True when the body reads neighbouring lanes through `dFdx`/`dFdy`/`fwidth`. A compacted
    /// shader lowers those ops to the packed `Deriv` tag and empties `ops`, so scan both streams.
    pub fn uses_explicit_derivatives(&self) -> bool {
        uses_explicit_derivatives(&self.ops)
            || self
                .fast_ops
                .as_deref()
                .is_some_and(|ops| ops.iter().any(|op| op.tag() == Tag::Deriv))
    }

    /// Replaces `ops` with its self-contained lowering when the whole program fits the packed
    /// form, shrinks every vector to its length, and drops reflection tables only link reads.
    pub fn compact_for_program(&mut self) {
        if self.fast_ops.is_none() && self.num_regs <= crate::shader::vm::FAST_REG_CAP {
            if let Some(fast) = crate::shader::vm::fast_op::try_lower(&self.ops) {
                self.fast_ops = Some(fast);
                self.ops = Vec::new();
            }
        }
        self.ops.shrink_to_fit();
        self.setup_ops.shrink_to_fit();
        self.const_inits.shrink_to_fit();
        self.uniform_inits.shrink_to_fit();
        self.const_pool.shrink_to_fit();
        self.reflection.attributes = Vec::new();
        self.reflection.varyings = Vec::new();
        self.reflection.uniforms = Vec::new();
        self.reflection.link_sigs = None;
    }

    /// Allocated bytes of the compiled op streams and initializers, at their real capacities.
    pub fn compiled_op_bytes(&self) -> usize {
        let fast = self
            .fast_ops
            .as_ref()
            .map_or(0, |ops| ops.len() * size_of::<FastOp>());
        fast + self.ops.capacity() * size_of::<Op>()
            + self.setup_ops.capacity() * size_of::<Op>()
            + self.const_inits.capacity() * size_of::<(u16, f32)>()
            + self.uniform_inits.capacity() * size_of::<(u16, u16)>()
    }
}

/// Unoptimized frontend output prior to optimization and verification.
#[derive(Clone, Debug)]
pub struct RawShader {
    pub stage: ShaderStage,
    pub ops: Vec<Op>,
    pub num_regs: u16,
    pub const_inits: Vec<(u16, f32)>,
    pub uniform_inits: Vec<(u16, u16)>,
    pub one_reg: u16,
    pub reflection: ShaderReflection,
}

impl RawShader {
    /// Converts directly to an unoptimized `CompiledShader` (used by differential opt tests).
    pub fn unoptimized(mut self) -> CompiledShader {
        // The flag describes the body, so it is computed here too: a caller that never runs the
        // optimizer must still report its quad-neighbour reads.
        self.reflection.needs_quad_neighbours = needs_quad_neighbours(&self.ops);
        CompiledShader {
            id: 0,
            stage: self.stage,
            setup_ops: Vec::new(),
            ops: self.ops,
            num_regs: self.num_regs as usize,
            const_inits: self.const_inits,
            uniform_inits: self.uniform_inits,
            const_pool: Vec::new(),
            fast_ops: None,
            reflection: self.reflection,
        }
    }
}

/// One bound `sampler2DShadow` unit resolved once for a run of taps that share a sampler, so a
/// multi-tap shadow loop skips the level, wrap, filter and compare dispatch on every tap.
#[derive(Clone, Copy)]
pub struct FastShadowUnit<'a> {
    pub(crate) depth: &'a [f32],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) y_flipped: bool,
    pub(crate) linear: bool,
    pub(crate) func: u32,
}

/// Texture lookup contract called by the SIMD shader VM for each 2x2 quad (`Lane4`).
pub trait TextureSampler {
    /// True when a bound sampler samples mipmaps or uses different min/mag filters, so its
    /// implicit LOD depends on lane derivatives. A `false` sampler needs no helper lanes.
    fn any_mip_or_dual_filter(&self) -> bool {
        false
    }

    /// True when a bound sampler reads exact texels or compare values, which coarse VRS
    /// quad-centre sampling cannot reproduce.
    fn has_vrs_incompatible_sampler(&self) -> bool {
        false
    }

    /// Like [`Self::has_vrs_incompatible_sampler`], but accepts `NEAREST` filters; compare
    /// modes, integer textures and array/3D mip samplers still reject.
    fn has_vrs_incompatible_sampler_allowing_nearest(&self) -> bool {
        self.has_vrs_incompatible_sampler()
    }

    /// Samples each live quad of a 16-lane batch.
    fn sample_2d_16(
        &self,
        sampler: u8,
        u: &crate::math::Lane16,
        v: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        *out = [crate::math::Lane16::zero(); 4];
        for q in 0..4 {
            if active.0[q].any_true() {
                for (dst, value) in out.iter_mut().zip(self.sample_2d(sampler, u.0[q], v.0[q])) {
                    dst.0[q] = value;
                }
            }
        }
    }

    /// Samples each live quad using per-lane screen-space UV gradients
    /// `(du_dx, du_dy, dv_dx, dv_dy)` for mipmap LOD instead of 2x2 lane differences.
    #[allow(clippy::too_many_arguments)]
    fn sample_2d_grad_16(
        &self,
        sampler: u8,
        u: &crate::math::Lane16,
        v: &crate::math::Lane16,
        du_dx: &crate::math::Lane16,
        du_dy: &crate::math::Lane16,
        dv_dx: &crate::math::Lane16,
        dv_dy: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        let (w, h) = self.texture_size_2d(sampler, 0);
        let wf = Lane4::splat_f32(w);
        let hf = Lane4::splat_f32(h);
        let zero = Lane4::zero();
        let min_pos = Lane4::splat_f32(f32::MIN_POSITIVE);
        let half = Lane4::splat_f32(0.5);
        let mut rho = [zero; 4];
        for (q, slot) in rho.iter_mut().enumerate() {
            let ux = du_dx.0[q].mul(wf);
            let vx = dv_dx.0[q].mul(hf);
            let uy = du_dy.0[q].mul(wf);
            let vy = dv_dy.0[q].mul(hf);
            let r = ux.mul(ux).add(vx.mul(vx)).max(uy.mul(uy).add(vy.mul(vy)));
            let valid = r.sub(r).eq(zero).and(r.ge(zero));
            let r = Lane4::select(valid, r, zero);
            *slot = r.max(min_pos).log2().mul(half);
        }
        let lod = crate::math::Lane16(rho);
        self.sample_2d_lod_16(sampler, u, v, &lod, active, out);
    }

    /// Resolves one bound unit to a kernel a run of taps on that unit can reuse, so a
    /// multi-tap shader resolves the level, filter and wrap once instead of once per tap.
    fn fast_2d_unit(&self, _sampler: u8) -> Option<crate::texture::Fast2DUnit<'_>> {
        None
    }

    /// Inline 2D texture descriptor for an emitted Gale shader module, or `None` when the
    /// sampler needs the host call instead.
    fn gale_tex2d_desc(&self, _sampler: u8) -> Option<crate::shader::gale::GaleTex2DDesc> {
        None
    }

    /// Inline cube texture descriptor for an emitted Gale shader module, or `None` when the
    /// sampler needs the host call instead.
    fn gale_cube_desc(&self, _sampler: u8) -> Option<crate::shader::gale::GaleCubeDesc> {
        None
    }

    /// Resolves one bound shadow unit to the tight clamp depth kernel a tap run can reuse,
    /// so a multi-tap shadow loop resolves the level and compare once instead of per tap.
    fn fast_shadow_unit(&self, _sampler: u8) -> Option<FastShadowUnit<'_>> {
        None
    }

    /// Borrows the base mip level and sampler state of a single-level `Tex2D` unit for
    /// zero-copy whole-pass kernels such as separable 1D convolution.
    fn separable_2d_level(
        &self,
        _sampler: u8,
    ) -> Option<(&crate::texture::MipLevel, &crate::texture::SamplerState)> {
        None
    }

    /// True when sampling `sampler` as a 2D texture is guaranteed to yield opaque black
    /// `[0, 0, 0, 1]` (unbound unit, wrong target, or no base level).
    fn is_missing_2d(&self, _sampler: u8) -> bool {
        false
    }

    /// `sample_2d_16` with `bias` added to every implicit LOD before its clamp, so a caller
    /// that packs 2-pixel-spaced super-quad centres recovers the true screen-space level.
    fn sample_2d_16_biased(
        &self,
        sampler: u8,
        u: &crate::math::Lane16,
        v: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
        _bias: f32,
    ) {
        self.sample_2d_16(sampler, u, v, active, out);
    }

    /// Samples each live quad at its explicit LOD.
    fn sample_2d_lod_16(
        &self,
        sampler: u8,
        u: &crate::math::Lane16,
        v: &crate::math::Lane16,
        lod: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        *out = [crate::math::Lane16::zero(); 4];
        for q in 0..4 {
            if active.0[q].any_true() {
                let colors = self.sample_2d_lod(sampler, u.0[q], v.0[q], lod.0[q]);
                for (dst, value) in out.iter_mut().zip(colors) {
                    dst.0[q] = value;
                }
            }
        }
    }

    /// Samples each live quad of cube directions.
    fn sample_cube_16(
        &self,
        sampler: u8,
        x: &crate::math::Lane16,
        y: &crate::math::Lane16,
        z: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        *out = [crate::math::Lane16::zero(); 4];
        for q in 0..4 {
            if active.0[q].any_true() {
                let colors = self.sample_cube(sampler, x.0[q], y.0[q], z.0[q]);
                for (dst, value) in out.iter_mut().zip(colors) {
                    dst.0[q] = value;
                }
            }
        }
    }

    /// `sample_cube_16` with `bias` added to every implicit LOD before its clamp.
    #[allow(clippy::too_many_arguments)]
    fn sample_cube_16_biased(
        &self,
        sampler: u8,
        x: &crate::math::Lane16,
        y: &crate::math::Lane16,
        z: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
        _bias: f32,
    ) {
        self.sample_cube_16(sampler, x, y, z, active, out);
    }

    /// Samples 2D texture at `sampler` with automatic 2x2 quad mip LOD from `dfdx`/`dfdy`.
    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4];

    /// Samples 2D texture at `sampler` using explicit mip level `lod`.
    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4];

    /// Samples cube-map texture at `sampler` along 3D direction `(x, y, z)`.
    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4];

    /// Unfiltered integer texel fetch at `(x, y)` and mip `lod`.
    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4];

    /// Fetches each live quad of a 16-lane batch, matching the per-quad `texel_fetch_2d` writes.
    fn texel_fetch_2d_16(
        &self,
        sampler: u8,
        x: &crate::math::Lane16,
        y: &crate::math::Lane16,
        lod: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        for q in 0..4 {
            if !active.0[q].any_true() {
                continue;
            }
            let rgba = self.texel_fetch_2d(sampler, x.0[q], y.0[q], lod.0[q]);
            for c in 0..4 {
                out[c].0[q] = rgba[c];
            }
        }
    }

    /// Returns `(width, height)` of the texture bound to `sampler` at mip `lod`.
    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32);

    /// Samples a cube map at an explicit LOD. A sampler without a LOD path reuses its
    /// implicit-LOD lookup, which is the base level for every unfiltered mip chain.
    #[allow(clippy::too_many_arguments)]
    fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &crate::math::Lane16,
        y: &crate::math::Lane16,
        z: &crate::math::Lane16,
        _lod: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        self.sample_cube_16(slot as u8, x, y, z, active, out);
    }

    /// Compares `ref_z` against a 2D shadow map; a sampler without depth hardware passes.
    fn sample_2d_shadow_16(
        &self,
        _slot: usize,
        _u: &crate::math::Lane16,
        _v: &crate::math::Lane16,
        _ref_z: &crate::math::Lane16,
        _active: &crate::math::Lane16,
    ) -> crate::math::Lane16 {
        crate::math::Lane16::splat_f32(1.0)
    }

    /// Compares `ref_z` against a cube shadow map face selected by `(x, y, z)`.
    #[allow(clippy::too_many_arguments)]
    fn sample_cube_shadow_16(
        &self,
        _slot: usize,
        _x: &crate::math::Lane16,
        _y: &crate::math::Lane16,
        _z: &crate::math::Lane16,
        _ref_z: &crate::math::Lane16,
        _active: &crate::math::Lane16,
    ) -> crate::math::Lane16 {
        crate::math::Lane16::splat_f32(1.0)
    }

    /// Compares `ref_z` against a 2D array shadow map layer selected by `layer`.
    #[allow(clippy::too_many_arguments)]
    fn sample_2d_array_shadow_16(
        &self,
        _slot: usize,
        _u: &crate::math::Lane16,
        _v: &crate::math::Lane16,
        _layer: &crate::math::Lane16,
        _ref_z: &crate::math::Lane16,
        _active: &crate::math::Lane16,
    ) -> crate::math::Lane16 {
        crate::math::Lane16::splat_f32(1.0)
    }

    /// Samples a 2D array layer; a sampler without array textures returns transparent black.
    fn sample_2d_array_16(
        &self,
        _slot: usize,
        _u: &crate::math::Lane16,
        _v: &crate::math::Lane16,
        _layer: &crate::math::Lane16,
        _active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        *out = [crate::math::Lane16::zero(); 4];
    }

    /// Samples a 2D array layer at an explicit LOD.
    #[allow(clippy::too_many_arguments)]
    fn sample_2d_array_lod_16(
        &self,
        slot: usize,
        u: &crate::math::Lane16,
        v: &crate::math::Lane16,
        layer: &crate::math::Lane16,
        _lod: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        self.sample_2d_array_16(slot, u, v, layer, active, out);
    }

    /// Samples a 3D texture; a sampler without volume textures returns transparent black.
    fn sample_3d_16(
        &self,
        _slot: usize,
        _u: &crate::math::Lane16,
        _v: &crate::math::Lane16,
        _w: &crate::math::Lane16,
        _active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        *out = [crate::math::Lane16::zero(); 4];
    }

    /// Samples a 3D texture at an explicit LOD.
    #[allow(clippy::too_many_arguments)]
    fn sample_3d_lod_16(
        &self,
        slot: usize,
        u: &crate::math::Lane16,
        v: &crate::math::Lane16,
        w: &crate::math::Lane16,
        _lod: &crate::math::Lane16,
        active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        self.sample_3d_16(slot, u, v, w, active, out);
    }

    /// Unfiltered 2D array texel fetch at `(x, y, layer)` and mip `lod`.
    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_2d_array_16(
        &self,
        _slot: usize,
        _x: &crate::math::Lane16,
        _y: &crate::math::Lane16,
        _layer: &crate::math::Lane16,
        _lod: &crate::math::Lane16,
        _active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        *out = [crate::math::Lane16::zero(); 4];
    }

    /// Unfiltered 3D texel fetch at `(x, y, z)` and mip `lod`.
    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_3d_16(
        &self,
        _slot: usize,
        _x: &crate::math::Lane16,
        _y: &crate::math::Lane16,
        _z: &crate::math::Lane16,
        _lod: &crate::math::Lane16,
        _active: &crate::math::Lane16,
        out: &mut [crate::math::Lane16; 4],
    ) {
        *out = [crate::math::Lane16::zero(); 4];
    }

    /// Returns `(width, height, depth)` of the texture bound to `slot` at mip `lod`.
    fn texture_size_3d(&self, _slot: usize, _lod: i32) -> (u32, u32, u32) {
        (0, 0, 0)
    }
}

/// Null sampler returning opaque black `(0, 0, 0, 1)` for unbound slots or unit tests.
pub struct NullSampler;

impl TextureSampler for NullSampler {
    fn sample_2d(&self, _sampler: u8, _u: Lane4, _v: Lane4) -> [Lane4; 4] {
        [
            Lane4::zero(),
            Lane4::zero(),
            Lane4::zero(),
            Lane4::splat_f32(1.0),
        ]
    }

    fn sample_2d_lod(&self, _sampler: u8, _u: Lane4, _v: Lane4, _lod: Lane4) -> [Lane4; 4] {
        [
            Lane4::zero(),
            Lane4::zero(),
            Lane4::zero(),
            Lane4::splat_f32(1.0),
        ]
    }

    fn sample_cube(&self, _sampler: u8, _x: Lane4, _y: Lane4, _z: Lane4) -> [Lane4; 4] {
        [
            Lane4::zero(),
            Lane4::zero(),
            Lane4::zero(),
            Lane4::splat_f32(1.0),
        ]
    }

    fn texel_fetch_2d(&self, _sampler: u8, _x: Lane4, _y: Lane4, _lod: Lane4) -> [Lane4; 4] {
        [
            Lane4::zero(),
            Lane4::zero(),
            Lane4::zero(),
            Lane4::splat_f32(1.0),
        ]
    }

    fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
        (1.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::Op;

    #[test]
    fn op_stays_within_the_twelve_byte_budget() {
        // `FastOp` carries its own 8-byte assertion; this is the wide op the optimizer copies.
        assert_eq!(core::mem::size_of::<Op>(), 12);
    }
}
