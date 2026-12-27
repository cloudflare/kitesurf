// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Textures, mipmaps, wrap/filter modes, and cube-map sampling.

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{GlApi, TextureSampler, MAX_SAMPLERS};
use std::rc::Rc;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4, f32x4_convert_i32x4, f32x4_convert_u32x4, f32x4_extract_lane, f32x4_ge, f32x4_lt,
    f32x4_mul, f32x4_nearest, f32x4_replace_lane, f32x4_splat, i8x16_bitmask, i8x16_shuffle,
    i16x8_add, i16x8_mul, i16x8_shl, i16x8_sub, i32x4, i32x4_add, i32x4_eq, i32x4_extend_low_i16x8,
    i32x4_extract_lane, i32x4_ge, i32x4_gt, i32x4_lt, i32x4_max, i32x4_min, i32x4_mul, i32x4_ne,
    i32x4_shl, i32x4_shr, i32x4_shuffle, i32x4_splat, i32x4_sub, i64x2, i64x2_extract_lane,
    u16x8_extend_high_u8x16, u16x8_extend_low_u8x16, u16x8_narrow_i32x4, u32x4,
    u32x4_extend_low_u16x8, u32x4_lt, u32x4_shr, u32x4_splat, v128, v128_and, v128_or, v128_xor,
};

#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
))]
use core::arch::wasm32::v128_bitselect;

#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    target_feature = "relaxed-simd"
))]
use core::arch::wasm32::i32x4_relaxed_laneselect;

const GL_INVALID_ENUM: u32 = 0x0500;
const GL_INVALID_VALUE: u32 = 0x0501;
const GL_INVALID_OPERATION: u32 = 0x0502;

/// Largest supported texture edge in texels.
pub const MAX_TEXTURE_DIM: u32 = 4096;

/// Highest mip level index accepted by `upload_2d` and `sub_image_2d`.
const MAX_MIP_LEVELS: usize = 32;

/// Levels with fewer texels stay in expanded `U8`/`F32` storage so the hot, L2-resident
/// samplers keep their zero-trap kernels and never pay a per-texel unpack branch.
pub(crate) const PACK_MIN_TEXELS: usize = 262_144;

/// Address mode for one texture axis (`GL_TEXTURE_WRAP_S` / `GL_TEXTURE_WRAP_T`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrapMode {
    Repeat,
    ClampToEdge,
    MirroredRepeat,
}

impl WrapMode {
    /// Decodes `GL_REPEAT`, `GL_CLAMP_TO_EDGE`, or `GL_MIRRORED_REPEAT`.
    pub fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x2901 => Some(Self::Repeat),
            0x812F => Some(Self::ClampToEdge),
            0x8370 => Some(Self::MirroredRepeat),
            _ => None,
        }
    }
}

/// Minification or magnification filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterMode {
    Nearest,
    Linear,
}

impl FilterMode {
    /// Decodes `GL_NEAREST` or `GL_LINEAR`.
    pub fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x2600 => Some(Self::Nearest),
            0x2601 => Some(Self::Linear),
            _ => None,
        }
    }
}

/// Mipmap interpolation mode selected by the combined `GL_TEXTURE_MIN_FILTER`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MipFilterMode {
    None,
    Nearest,
    Linear,
}

/// Storage format of an uploaded texture level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TexFormat {
    Rgba8,
    Rgb8,
    Alpha8,
    Luminance8,
    LuminanceAlpha8,
    R8,
    Rg8,
    R32F,
    Rg32F,
    Rgba16F,
    Rgba32F,
    Depth32F,
    Srgb8,
    Srgb8Alpha8,
    Depth24Stencil8,
    R8I,
    R8Ui,
    R16I,
    R16Ui,
    R32I,
    R32Ui,
    Rg8I,
    Rg8Ui,
    Rg16I,
    Rg16Ui,
    Rg32I,
    Rg32Ui,
    Rgba8I,
    Rgba8Ui,
    Rgba16I,
    Rgba16Ui,
    Rgba32I,
    Rgba32Ui,
    Compressed(CompressedFormat),
}

impl TexFormat {
    /// Decodes the WebGL 1 & 2 internal/format enums this module understands.
    pub fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x1908 | 0x8058 | 0x8056 | 0x8057 => Some(Self::Rgba8),
            0x1907 | 0x8051 | 0x8D62 => Some(Self::Rgb8),
            0x1906 => Some(Self::Alpha8),
            0x1909 => Some(Self::Luminance8),
            0x190A => Some(Self::LuminanceAlpha8),
            0x8229 => Some(Self::R8),
            0x822B => Some(Self::Rg8),
            // Half-float, signed-normalized and packed HDR formats share F16-backed storage.
            0x881A | 0x881B | 0x822D | 0x822F | 0x8F94..=0x8F97 | 0x8059 | 0x8C3A | 0x8C3D => {
                Some(Self::Rgba16F)
            }
            0x822E => Some(Self::R32F),
            0x8230 => Some(Self::Rg32F),
            0x8814 | 0x8815 => Some(Self::Rgba32F),
            0x8C40 | 0x8C41 => Some(Self::Srgb8),
            0x8C42 | 0x8C43 => Some(Self::Srgb8Alpha8),
            0x88F0 | 0x84F9 | 0x8CAD => Some(Self::Depth24Stencil8),
            // Every other depth format this renderer supports samples as 32-bit float.
            0x1902 | 0x81A5 | 0x81A6 | 0x8CAC => Some(Self::Depth32F),
            // GLES 3.0 sized integer internal formats.
            0x8231 => Some(Self::R8I),
            0x8232 => Some(Self::R8Ui),
            0x8233 => Some(Self::R16I),
            0x8234 => Some(Self::R16Ui),
            0x8235 => Some(Self::R32I),
            0x8236 => Some(Self::R32Ui),
            0x8237 => Some(Self::Rg8I),
            0x8238 => Some(Self::Rg8Ui),
            0x8239 => Some(Self::Rg16I),
            0x823A => Some(Self::Rg16Ui),
            0x823B => Some(Self::Rg32I),
            0x823C => Some(Self::Rg32Ui),
            0x8D8F | 0x8D8E => Some(Self::Rgba8I),
            0x8D7D | 0x8D7C => Some(Self::Rgba8Ui),
            0x8D89 | 0x8D88 => Some(Self::Rgba16I),
            0x8D77 | 0x8D76 => Some(Self::Rgba16Ui),
            0x906F => Some(Self::Rgba16Ui),
            0x8D83 | 0x8D82 => Some(Self::Rgba32I),
            0x8D71 | 0x8D70 => Some(Self::Rgba32Ui),
            _ => CompressedFormat::from_gl(gl).map(Self::Compressed),
        }
    }

    /// Number of source components per texel (packed types ignore this).
    pub fn channels(self) -> usize {
        match self {
            Self::Rgba8
            | Self::Rgba16F
            | Self::Rgba32F
            | Self::Srgb8Alpha8
            | Self::Rgba8I
            | Self::Rgba8Ui
            | Self::Rgba16I
            | Self::Rgba16Ui
            | Self::Rgba32I
            | Self::Rgba32Ui => 4,
            Self::Rgb8 | Self::Srgb8 => 3,
            Self::LuminanceAlpha8
            | Self::Rg8
            | Self::Rg32F
            | Self::Rg8I
            | Self::Rg8Ui
            | Self::Rg16I
            | Self::Rg16Ui
            | Self::Rg32I
            | Self::Rg32Ui => 2,
            Self::Alpha8
            | Self::Luminance8
            | Self::R8
            | Self::R32F
            | Self::Depth32F
            | Self::Depth24Stencil8
            | Self::R8I
            | Self::R8Ui
            | Self::R16I
            | Self::R16Ui
            | Self::R32I
            | Self::R32Ui => 1,
            Self::Compressed(cf) => cf.channels(),
        }
    }

    /// True for half-float, full-float and depth storage formats.
    pub fn is_float(self) -> bool {
        matches!(
            self,
            Self::Rgba16F
                | Self::Rgba32F
                | Self::R32F
                | Self::Rg32F
                | Self::Depth32F
                | Self::Depth24Stencil8
        )
    }

    /// True for formats stored as four half-float channels (8 B/texel).
    pub fn stores_f16(self) -> bool {
        matches!(self, Self::Rgba16F)
    }

    /// True for depth/stencil storage, which repeats depth across `rgb` and sets `a = 1`.
    pub fn is_depth(self) -> bool {
        matches!(self, Self::Depth32F | Self::Depth24Stencil8)
    }

    /// True for `SRGB8`/`SRGB8_ALPHA8` and sRGB S3TC formats, decoded through the sRGB LUT.
    pub fn is_srgb(self) -> bool {
        matches!(self, Self::Srgb8 | Self::Srgb8Alpha8)
            || matches!(self, Self::Compressed(cf) if cf.is_srgb())
    }

    /// True for block-compressed S3TC and RGTC storage.
    pub fn is_compressed(self) -> bool {
        matches!(self, Self::Compressed(_))
    }

    /// Compressed format of this storage, or `None` for uncompressed formats.
    pub fn compressed_format(self) -> Option<CompressedFormat> {
        match self {
            Self::Compressed(cf) => Some(cf),
            _ => None,
        }
    }

    /// True for the GLES 3.0 sized integer formats (`isampler`/`usampler`).
    pub fn is_integer(self) -> bool {
        matches!(
            self,
            Self::R8I
                | Self::R8Ui
                | Self::R16I
                | Self::R16Ui
                | Self::R32I
                | Self::R32Ui
                | Self::Rg8I
                | Self::Rg8Ui
                | Self::Rg16I
                | Self::Rg16Ui
                | Self::Rg32I
                | Self::Rg32Ui
                | Self::Rgba8I
                | Self::Rgba8Ui
                | Self::Rgba16I
                | Self::Rgba16Ui
                | Self::Rgba32I
                | Self::Rgba32Ui
        )
    }

    /// True for 8-bit integer formats stored compactly in `TexelData::U8` (4 B/texel).
    pub fn is_u8_integer(self) -> bool {
        matches!(
            self,
            Self::R8I | Self::R8Ui | Self::Rg8I | Self::Rg8Ui | Self::Rgba8I | Self::Rgba8Ui
        )
    }

    /// True for signed integer formats, whose 8-bit lanes sign-extend into 32 bits.
    pub fn is_signed_integer(self) -> bool {
        matches!(
            self,
            Self::R8I
                | Self::Rg8I
                | Self::Rgba8I
                | Self::R16I
                | Self::Rg16I
                | Self::Rgba16I
                | Self::R32I
                | Self::Rg32I
                | Self::Rgba32I
        )
    }
}

/// Element type of the client-side pixel array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TexDataType {
    UnsignedByte,
    Byte,
    UnsignedShort,
    Short,
    UnsignedInt,
    Int,
    Float,
    HalfFloat,
    UnsignedInt248,
    UnsignedShort565,
    UnsignedShort4444,
    UnsignedShort5551,
    UnsignedInt2101010Rev,
    UnsignedInt10F11F11FRev,
    UnsignedInt5999Rev,
    Float32UnsignedInt248Rev,
}

impl TexDataType {
    /// Decodes the `GL_UNSIGNED_*` and `GL_*FLOAT` pixel type enums.
    pub fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x1401 => Some(Self::UnsignedByte),
            0x1400 => Some(Self::Byte),
            0x1403 => Some(Self::UnsignedShort),
            0x1402 => Some(Self::Short),
            0x1405 => Some(Self::UnsignedInt),
            0x1404 => Some(Self::Int),
            0x1406 => Some(Self::Float),
            0x140B | 0x8D61 => Some(Self::HalfFloat),
            0x84FA => Some(Self::UnsignedInt248),
            0x8363 => Some(Self::UnsignedShort565),
            0x8033 => Some(Self::UnsignedShort4444),
            0x8034 => Some(Self::UnsignedShort5551),
            0x8368 => Some(Self::UnsignedInt2101010Rev),
            0x8C3B => Some(Self::UnsignedInt10F11F11FRev),
            0x8C3E => Some(Self::UnsignedInt5999Rev),
            0x8DAD => Some(Self::Float32UnsignedInt248Rev),
            _ => None,
        }
    }
}

/// Decoded `GL_UNPACK_*` pixel-store state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnpackParams {
    pub alignment: usize,
    pub flip_y: bool,
    pub premultiply_alpha: bool,
    /// `GL_UNPACK_ROW_LENGTH` in pixels; `0` means the upload width.
    pub row_length: usize,
    /// `GL_UNPACK_SKIP_PIXELS` skipped at the start of every source row.
    pub skip_pixels: usize,
    /// `GL_UNPACK_SKIP_ROWS` skipped before the first source row.
    pub skip_rows: usize,
    /// `GL_UNPACK_IMAGE_HEIGHT` in pixels; `0` means the upload height (3D only).
    pub image_height: u32,
    /// `GL_UNPACK_SKIP_IMAGES` skipped before the first source image (3D only).
    pub skip_images: u32,
}

impl Default for UnpackParams {
    fn default() -> Self {
        Self {
            alignment: 4,
            flip_y: false,
            premultiply_alpha: false,
            row_length: 0,
            skip_pixels: 0,
            skip_rows: 0,
            image_height: 0,
            skip_images: 0,
        }
    }
}

/// Per-unit sampler object state (`glTexParameteri`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerState {
    pub min_filter: FilterMode,
    pub mip_filter: MipFilterMode,
    pub mag_filter: FilterMode,
    pub wrap_s: WrapMode,
    pub wrap_t: WrapMode,
    pub wrap_r: WrapMode,
    pub base_level: usize,
    pub max_level: usize,
    pub min_lod: f32,
    pub max_lod: f32,
    /// Implicit-LOD offset, `0.0` for a 1-pixel-spaced 2x2 quad and `-1.0` for a 4x4
    /// super-quad whose four lane centres are 2 pixels apart.
    pub lod_bias: f32,
    pub compare_mode: u32,
    pub compare_func: u32,
    /// `EXT_texture_filter_anisotropic` level, clamped to the advertised capability.
    pub max_anisotropy: f32,
    /// WebGL 2 samples depth textures as `(D, 0, 0, 1)`; WebGL 1 `WEBGL_depth_texture`
    /// keeps the legacy `(D, D, D, 1)` luminance expansion.
    pub depth_red_only: bool,
}

impl Default for SamplerState {
    fn default() -> Self {
        Self {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            wrap_r: WrapMode::Repeat,
            base_level: 0,
            max_level: 1000,
            min_lod: -1000.0,
            max_lod: 1000.0,
            lod_bias: 0.0,
            compare_mode: 0,
            compare_func: 0x0203,
            max_anisotropy: 1.0,
            depth_red_only: false,
        }
    }
}

impl SamplerState {
    /// WebGL default texture state: `TEXTURE_MIN_FILTER = NEAREST_MIPMAP_LINEAR`.
    pub fn gl_default() -> Self {
        Self {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Linear,
            ..Self::default()
        }
    }

    /// Reachable `(base, last)` level indices for a face holding `count` levels.
    #[inline(always)]
    pub fn level_range(&self, count: usize) -> (usize, usize) {
        if count == 0 {
            return (0, 0);
        }
        let last = count - 1;
        let base = self.base_level.min(last);
        (base, self.max_level.clamp(base, last))
    }

    /// LOD clamp from `min_lod`/`max_lod`; non-finite LODs pass through unchanged.
    #[inline(always)]
    pub fn clamp_lod(&self, lod: f32) -> f32 {
        if lod.is_finite() {
            lod.max(self.min_lod).min(self.max_lod)
        } else {
            lod
        }
    }

    /// Implicit 2D LOD of one `Lane4`, including the super-quad `lod_bias` before the clamp.
    #[inline(always)]
    pub fn implicit_lod(&self, u: Lane4, v: Lane4, width: u32, height: u32) -> f32 {
        self.clamp_lod(quad_lod_uniform(u, v, width, height) + self.lod_bias)
    }

    /// Largest `rho` (not squared) that still selects the mag filter, `2^-lod_bias`.
    #[inline(always)]
    pub fn mag_rho(&self) -> f32 {
        exp2_bias_exact(-self.lod_bias)
    }

    /// Squared sibling of `mag_rho`, `2^(-2 * lod_bias)`.
    #[inline(always)]
    pub fn mag_rho_sq(&self) -> f32 {
        exp2_bias_exact(-2.0 * self.lod_bias)
    }

    /// Sets the min filter from a combined `GL_TEXTURE_MIN_FILTER` enum.
    pub fn set_min_gl(&mut self, gl: u32) -> bool {
        let (filter, mip) = match gl {
            0x2600 => (FilterMode::Nearest, MipFilterMode::None),
            0x2601 => (FilterMode::Linear, MipFilterMode::None),
            0x2700 => (FilterMode::Nearest, MipFilterMode::Nearest),
            0x2701 => (FilterMode::Linear, MipFilterMode::Nearest),
            0x2702 => (FilterMode::Nearest, MipFilterMode::Linear),
            0x2703 => (FilterMode::Linear, MipFilterMode::Linear),
            _ => return false,
        };
        self.min_filter = filter;
        self.mip_filter = mip;
        true
    }

    /// Sets the mag filter from `GL_TEXTURE_MAG_FILTER`.
    pub fn set_mag_gl(&mut self, gl: u32) -> bool {
        match FilterMode::from_gl(gl) {
            Some(f) => {
                self.mag_filter = f;
                true
            }
            None => false,
        }
    }

    /// Sets the S wrap mode from `GL_TEXTURE_WRAP_S`.
    pub fn set_wrap_s_gl(&mut self, gl: u32) -> bool {
        match WrapMode::from_gl(gl) {
            Some(w) => {
                self.wrap_s = w;
                true
            }
            None => false,
        }
    }

    /// Sets the T wrap mode from `GL_TEXTURE_WRAP_T`.
    pub fn set_wrap_t_gl(&mut self, gl: u32) -> bool {
        match WrapMode::from_gl(gl) {
            Some(w) => {
                self.wrap_t = w;
                true
            }
            None => false,
        }
    }

    /// Sets the R wrap mode from `GL_TEXTURE_WRAP_R` (3D textures only).
    pub fn set_wrap_r_gl(&mut self, gl: u32) -> bool {
        match WrapMode::from_gl(gl) {
            Some(w) => {
                self.wrap_r = w;
                true
            }
            None => false,
        }
    }
}

/// Texel payload. `U8`/`F32` are expanded RGBA; the compact variants store only the channels
/// their format keeps, so sampling expands them from `MipLevel::format` bit-exactly.
#[derive(Clone, Debug)]
pub enum TexelData {
    U8(Vec<u8>),
    F32(Rc<Vec<f32>>),
    /// Four IEEE-754 binary16 channels per texel, 8 bytes per texel for `Rgba16F`.
    F16(Vec<u16>),
    /// One `f32` depth per texel; samples as `[d, d, d, 1]` like the old `F32` depth storage.
    Depth(Vec<f32>),
    /// One `f32` per texel for `R32F`; samples as `[r, 0, 0, 1]`.
    R32F(Vec<f32>),
    /// Two `f32`s per texel for `Rg32F`; samples as `[r, g, 0, 1]`.
    Rg32F(Vec<f32>),
    /// One byte per texel for `R8`, `Alpha8` or `Luminance8`.
    R8(Vec<u8>),
    /// Two bytes per texel for `Rg8` or `LuminanceAlpha8`.
    Rg8(Vec<u8>),
    /// Three bytes per texel plus one trailing pad byte, for opaque `Rgb8`/`Srgb8`.
    Rgb8(Vec<u8>),
    /// Two bytes per texel: RGB565 packed little-endian, alpha always 1. Halves texture RAM
    /// for large opaque diffuse levels; sampling expands it through `read_texel_fmt`.
    Rgb565(Vec<u16>),
    /// Raw S3TC/RGTC blocks, decoded per texel by `CompressedBlocks::decode_texel`.
    Compressed(CompressedBlocks),
}

impl TexelData {
    pub fn byte_size(&self) -> usize {
        match self {
            Self::U8(d) | Self::R8(d) | Self::Rg8(d) | Self::Rgb8(d) => d.len(),
            Self::Rgb565(d) | Self::F16(d) => d.len() * 2,
            Self::F32(d) => d.len() * 4,
            Self::Depth(d) | Self::R32F(d) | Self::Rg32F(d) => d.len() * 4,
            Self::Compressed(d) => d.byte_size(),
        }
    }

    /// True when the payload stores float texels, which the mip box filter must average in float.
    fn stores_float(&self) -> bool {
        matches!(
            self,
            Self::F32(_) | Self::F16(_) | Self::Depth(_) | Self::R32F(_) | Self::Rg32F(_)
        )
    }
}

/// Reverses the order of `row`-element rows across the `rows` entries of `data`.
fn swap_rows<T: Copy>(data: &mut [T], row: usize, rows: usize) {
    if row == 0 || rows <= 1 {
        return;
    }
    let rows = rows.min(data.len() / row);
    for r in 0..rows / 2 {
        let other = rows - 1 - r;
        let (lo, hi) = data.split_at_mut(other * row);
        lo[r * row..(r + 1) * row].swap_with_slice(&mut hi[..row]);
    }
}

/// One allocated mip level of one face.
#[derive(Clone, Debug)]
pub struct MipLevel {
    pub width: u32,
    pub height: u32,
    /// Images in the level: `1` for 2D/cube, the layer count for a 2D array, the depth for 3D.
    pub depth: u32,
    /// Internal format this level was uploaded with, which selects sRGB and integer decoding.
    pub format: TexFormat,
    /// Exact GL internal format and client type this level was created with; `0` when unset.
    pub gl_internal_format: u32,
    pub gl_type: u32,
    pub data: TexelData,
    /// True when rows are stored top-down (`RenderTarget` plane order, row 0 = top) instead of
    /// GL bottom-up. Only `balanced` FBO sync sets this on 2D attachments; samplers flip `v`
    /// and mutators call `ensure_gl_orientation` before GL-ordered writes.
    pub(crate) y_flipped: bool,
}

impl MipLevel {
    /// Allocates a level in GL orientation (`y_flipped == false`).
    pub(crate) fn new(
        width: u32,
        height: u32,
        depth: u32,
        format: TexFormat,
        data: TexelData,
    ) -> Self {
        Self {
            width,
            height,
            depth,
            format,
            gl_internal_format: 0,
            gl_type: 0,
            data,
            y_flipped: false,
        }
    }

    /// An allocated slot with no texels: a lower level no `texImage2D` call ever defined.
    fn empty() -> Self {
        Self::new(0, 0, 1, TexFormat::Rgba8, TexelData::U8(Vec::new()))
    }

    /// True when this level uses a floating-point depth internal format
    /// (`DEPTH_COMPONENT32F` or `DEPTH32F_STENCIL8`), which shadow compares do not clamp.
    #[inline(always)]
    pub(crate) fn is_float_depth(&self) -> bool {
        matches!(self.gl_internal_format, 0x8CAC | 0x8CAD)
    }

    /// True when rows are stored top-down (row 0 = top).
    #[inline(always)]
    pub(crate) fn y_flipped(&self) -> bool {
        self.y_flipped
    }

    /// Sets the row-orientation flag.
    #[inline(always)]
    pub(crate) fn set_y_flipped(&mut self, flipped: bool) {
        self.y_flipped = flipped;
    }

    /// Maps a GL-oriented linear texel index onto this level's stored row order.
    #[inline(always)]
    pub(crate) fn gl_index(&self, index: usize) -> usize {
        if !self.y_flipped() {
            return index;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return index;
        }
        let row = index / w;
        if row >= h {
            return index;
        }
        (h - 1 - row) * w + (index - row * w)
    }

    /// Expands a compact U8 `Rgba32F` level to `F32` texels so arbitrary floats can be stored.
    pub(crate) fn promote_u8_to_f32(&mut self) {
        if self.format != TexFormat::Rgba32F {
            return;
        }
        let values: Vec<f32> = match &self.data {
            TexelData::U8(bytes) => bytes.iter().map(|&b| b as f32 * (1.0 / 255.0)).collect(),
            _ => return,
        };
        self.data = TexelData::F32(Rc::new(values));
    }

    /// Swaps the stored rows into GL bottom-up order and clears `y_flipped`. Partial writes,
    /// mipmap generation and non-flip-aware reads call this before touching the texels.
    pub(crate) fn ensure_gl_orientation(&mut self) {
        if !self.y_flipped() {
            return;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        match &mut self.data {
            TexelData::U8(d) => swap_rows(d, w * 4, h),
            TexelData::F32(d) => swap_rows(Rc::make_mut(d).as_mut_slice(), w * 4, h),
            TexelData::F16(d) => swap_rows(d, w * 4, h),
            TexelData::Depth(d) => swap_rows(d, w, h),
            TexelData::R8(d) => swap_rows(d, w, h),
            TexelData::Rg8(d) => swap_rows(d, w * 2, h),
            TexelData::R32F(d) => swap_rows(d, w, h),
            TexelData::Rg32F(d) => swap_rows(d, w * 2, h),
            TexelData::Rgb8(d) => swap_rows(d, w * 3, h),
            TexelData::Rgb565(d) => swap_rows(d, w, h),
            TexelData::Compressed(_) => {}
        }
        self.set_y_flipped(false);
    }

    /// True when sampling this level must decode its RGB bytes through the sRGB LUT.
    pub fn is_srgb(&self) -> bool {
        self.format.is_srgb()
    }

    /// True when the level stores GLES 3.0 integer texels (`isampler`/`usampler`).
    pub fn is_integer(&self) -> bool {
        self.format.is_integer()
    }

    /// Texels in one image of the level.
    fn image_texels(&self) -> usize {
        (self.width as usize).saturating_mul(self.height as usize)
    }

    /// Expands a packed payload to `U8`/`F32` so a partial write can replace arbitrary
    /// channels. `R8`/`Rg8`/`Rgb8` expand through `format`; `Depth` becomes `F32` to stay
    /// lossless. The format tag is kept, so sampling still applies its channel rules.
    fn ensure_writable(&mut self) {
        let format = self.format;
        self.data = match core::mem::replace(&mut self.data, TexelData::U8(Vec::new())) {
            TexelData::U8(d) => TexelData::U8(d),
            TexelData::F32(d) => TexelData::F32(d),
            TexelData::F16(d) => TexelData::F16(d),
            TexelData::R32F(d) => TexelData::R32F(d),
            TexelData::Rg32F(d) => TexelData::Rg32F(d),
            TexelData::Depth(d) => {
                let mut out = Vec::with_capacity(d.len() * 4);
                for v in d {
                    out.extend_from_slice(&[v, v, v, 1.0]);
                }
                TexelData::F32(Rc::new(out))
            }
            TexelData::R8(d) => {
                let mut out = Vec::with_capacity(d.len() * 4);
                for v in d {
                    let px = match format {
                        TexFormat::Alpha8 => [0, 0, 0, v],
                        TexFormat::Luminance8 => [v, v, v, 255],
                        _ => [v, 0, 0, 255],
                    };
                    out.extend_from_slice(&px);
                }
                TexelData::U8(out)
            }
            TexelData::Rg8(d) => {
                let mut out = Vec::with_capacity(d.len() * 2);
                for px in d.chunks_exact(2) {
                    let (r, g) = (px[0], px[1]);
                    if format == TexFormat::LuminanceAlpha8 {
                        out.extend_from_slice(&[r, r, r, g]);
                    } else {
                        out.extend_from_slice(&[r, g, 0, 255]);
                    }
                }
                TexelData::U8(out)
            }
            TexelData::Rgb8(d) => {
                let mut out = Vec::with_capacity(d.len() / 3 * 4);
                for px in d.chunks_exact(3) {
                    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                TexelData::U8(out)
            }
            TexelData::Rgb565(d) => {
                let mut out = Vec::with_capacity(d.len() * 4);
                for v in d {
                    out.extend_from_slice(&[expand565_r(v), expand565_g(v), expand565_b(v), 255]);
                }
                TexelData::U8(out)
            }
            TexelData::Compressed(d) => TexelData::Compressed(d),
        };
    }

    /// Extra bytes `ensure_writable` allocates when it expands this level to RGBA storage,
    /// or `0` when the payload is already writable.
    pub fn writable_extra_bytes(&self) -> usize {
        let texels = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(self.depth.max(1) as usize);
        let promoted = match &self.data {
            TexelData::U8(_)
            | TexelData::F32(_)
            | TexelData::F16(_)
            | TexelData::R32F(_)
            | TexelData::Rg32F(_)
            | TexelData::Compressed(_) => return 0,
            // A compact depth level expands to `F32` RGBA, four floats per texel.
            TexelData::Depth(_) => texels.saturating_mul(16),
            TexelData::R8(_) | TexelData::Rg8(_) | TexelData::Rgb8(_) | TexelData::Rgb565(_) => {
                texels.saturating_mul(4)
            }
        };
        promoted.saturating_sub(self.data.byte_size())
    }
}

/// Padded seamless-sampling grid of one cube face level: `(size + 2)` texels per edge.
#[derive(Clone, Debug)]
pub(crate) enum CubeBorder {
    /// Expanded RGBA8 texels, four bytes each.
    U8(Box<[[u8; 4]]>),
    /// Packed RGB565 texels, two bytes each.
    Rgb565(Box<[u16]>),
}

impl CubeBorder {
    /// Bytes held by the padded texel grid.
    pub(crate) fn byte_size(&self) -> usize {
        match self {
            Self::U8(texels) => texels.len() * 4,
            Self::Rgb565(texels) => texels.len() * 2,
        }
    }
}

/// Zeroes the green and blue channels of a sampled depth texture for the WebGL 2
/// `(D, 0, 0, 1)` swizzle; leaves alpha untouched so out-of-range fetches stay `(0, 0, 0, 0)`.
#[inline(always)]
pub(super) fn swizzle_depth_lanes(c: &mut [Lane4; 4], red_only: bool) {
    if red_only {
        c[1] = Lane4::zero();
        c[2] = Lane4::zero();
    }
}

/// `[f32; 4]` sibling of [`swizzle_depth_lanes`].
#[inline(always)]
pub(super) fn swizzle_depth_f32(c: [f32; 4], red_only: bool) -> [f32; 4] {
    if red_only {
        [c[0], 0.0, 0.0, c[3]]
    } else {
        c
    }
}

/// Zeroes the green and blue channel rows of 16-lane sampled output for the WebGL 2
/// depth swizzle.
#[inline(always)]
pub(super) fn swizzle_depth_16(out: &mut [Lane16; 4], red_only: bool) {
    if red_only {
        out[1] = Lane16::zero();
        out[2] = Lane16::zero();
    }
}

/// Texture dimensionality.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureTarget {
    Tex2D,
    CubeMap,
    Tex2DArray,
    Tex3D,
}

/// Allocated texture storage plus sampler state.
#[derive(Clone, Debug)]
pub struct Texture {
    pub target: TextureTarget,
    pub sampler: SamplerState,
    pub is_float: bool,
    /// True once `bindTexture` has assigned this texture to a target.
    pub ever_bound: bool,
    faces: Vec<Vec<MipLevel>>,
    /// Padded seamless border grid per face and mip level; empty until rebuilt.
    pub(crate) cube_borders: [Vec<Option<CubeBorder>>; 6],
    /// Level count fixed by `allocate_storage` (`texStorage2D`), or `None` when mutable.
    immutable_levels: Option<usize>,
}

impl Texture {
    /// Padded seamless grid of one cube face level when built and valid.
    #[inline(always)]
    pub(crate) fn cube_border(&self, face: usize, level: usize) -> Option<&CubeBorder> {
        self.cube_borders.get(face)?.get(level)?.as_ref()
    }

    /// True when this texture's levels hold a depth format, including levels promoted to
    /// `F32` storage that keep their depth format tag.
    #[inline(always)]
    pub(super) fn is_depth_texture(&self) -> bool {
        self.faces
            .iter()
            .find_map(|levels| levels.first())
            .is_some_and(|level| level.format.is_depth())
    }

    /// True when sampling this texture must apply the WebGL 2 `(D, 0, 0, 1)` swizzle.
    #[inline(always)]
    pub(super) fn depth_red_only(&self, state: &SamplerState) -> bool {
        state.depth_red_only && self.is_depth_texture()
    }
}

mod bound;
pub mod compressed;
mod convert;
mod cube_face16;
mod cube_sample;
mod fast_level;
mod sample_3d;
mod sample_array;
mod sample_batch;
mod sample_f16;
mod sample_f32_vrs;
mod resize;
mod sample_level;
mod sample_packed;
mod sample_shadow;
mod sample_srgb;
mod sample_u8;
mod sample_u8_npot;
mod sample_u8_pot;
mod sampler_impl;
mod storage;
mod texel;
mod wrap;

#[cfg(test)]
mod tests;

pub(crate) use convert::{f16_to_f32, f32_to_f16};
#[cfg(test)]
pub(crate) use convert::u8_int_to_lane;
pub use bound::{BoundSamplers, CoarseLodSampler, Grad2DLodSampler, SUPER_QUAD_LOD_BIAS};
pub use self::compressed::{CompressedBlocks, CompressedFormat};
pub use sample_u8_pot::{resolve_fast_2d, Fast2DUnit};

use bound::*;
use convert::*;
use cube_sample::*;
use fast_level::*;
use sample_3d::*;
use sample_array::*;
use sample_batch::*;
use sample_f16::*;
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
use sample_f32_vrs::*;
use resize::*;
use sample_level::*;
use sample_packed::*;
use sample_shadow::*;
use sample_srgb::*;
use sample_u8::*;
use sample_u8_npot::*;
use sample_u8_pot::*;
use texel::*;
use wrap::*;
