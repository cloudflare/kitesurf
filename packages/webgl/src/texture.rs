// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Textures, mipmaps, wrap/filter modes, and cube-map sampling.

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{TextureSampler, MAX_SAMPLERS};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4, f32x4_convert_i32x4, f32x4_convert_u32x4, f32x4_extract_lane, f32x4_ge, f32x4_lt,
    f32x4_mul, f32x4_nearest, f32x4_replace_lane, f32x4_splat, i8x16_bitmask, i8x16_shuffle,
    i16x8_add, i16x8_eq, i16x8_mul, i16x8_ne, i16x8_shl, i16x8_sub, i32x4, i32x4_add, i32x4_eq,
    i32x4_extend_low_i16x8, i32x4_extract_lane, i32x4_gt, i32x4_lt, i32x4_max, i32x4_min,
    i32x4_mul, i32x4_ne, i32x4_shl, i32x4_shr, i32x4_shuffle, i32x4_splat, i32x4_sub, i64x2,
    i64x2_extract_lane, u16x8_extend_high_u8x16, u16x8_extend_low_u8x16, u16x8_narrow_i32x4,
    u16x8_shr, u32x4, u32x4_extend_low_u16x8, u32x4_lt, u32x4_shr, u32x4_splat, v128, v128_and,
    v128_or, v128_xor,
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

/// Largest supported texture edge in texels.
pub const MAX_TEXTURE_DIM: u32 = 4096;

/// Highest mip level index accepted by `upload_2d` and `sub_image_2d`.
const MAX_MIP_LEVELS: usize = 32;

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
}

impl TexFormat {
    /// Decodes the WebGL 1 & 2 internal/format enums this module understands.
    pub fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x1908 => Some(Self::Rgba8),
            0x1907 => Some(Self::Rgb8),
            0x1906 => Some(Self::Alpha8),
            0x1909 => Some(Self::Luminance8),
            0x190A => Some(Self::LuminanceAlpha8),
            0x8229 => Some(Self::R8),
            0x822B => Some(Self::Rg8),
            // 16-bit float and half-float internal formats share F32-backed storage.
            0x881A | 0x881B | 0x822D | 0x822F => Some(Self::Rgba16F),
            0x8814 | 0x8815 | 0x822E | 0x8230 => Some(Self::Rgba32F),
            0x8C41 => Some(Self::Srgb8),
            0x8C43 => Some(Self::Srgb8Alpha8),
            0x88F0 | 0x84F9 => Some(Self::Depth24Stencil8),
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
            0x8D8E => Some(Self::Rgba8I),
            0x8D7C => Some(Self::Rgba8Ui),
            0x8D88 => Some(Self::Rgba16I),
            0x8D76 => Some(Self::Rgba16Ui),
            0x8D82 => Some(Self::Rgba32I),
            0x8D70 => Some(Self::Rgba32Ui),
            _ => None,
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
            | Self::Rg8I
            | Self::Rg8Ui
            | Self::Rg16I
            | Self::Rg16Ui
            | Self::Rg32I
            | Self::Rg32Ui => 2,
            Self::Alpha8
            | Self::Luminance8
            | Self::R8
            | Self::Depth32F
            | Self::Depth24Stencil8
            | Self::R8I
            | Self::R8Ui
            | Self::R16I
            | Self::R16Ui
            | Self::R32I
            | Self::R32Ui => 1,
        }
    }

    /// True for half-float, full-float and depth storage formats.
    pub fn is_float(self) -> bool {
        matches!(
            self,
            Self::Rgba16F | Self::Rgba32F | Self::Depth32F | Self::Depth24Stencil8
        )
    }

    /// True for depth/stencil storage, which repeats depth across `rgb` and sets `a = 1`.
    pub fn is_depth(self) -> bool {
        matches!(self, Self::Depth32F | Self::Depth24Stencil8)
    }

    /// True for `SRGB8`/`SRGB8_ALPHA8`, whose RGB bytes decode through the sRGB LUT.
    pub fn is_srgb(self) -> bool {
        matches!(self, Self::Srgb8 | Self::Srgb8Alpha8)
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
    /// `EXT_texture_filter_anisotropic` level, always `1.0` because the sampler is isotropic.
    pub max_anisotropy: f32,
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
        }
    }
}

impl SamplerState {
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
    F32(Vec<f32>),
    /// Four IEEE-754 binary16 channels per texel, 8 bytes per texel for `Rgba16F`.
    F16(Vec<u16>),
    /// One `f32` depth per texel; samples as `[d, d, d, 1]` like the old `F32` depth storage.
    Depth(Vec<f32>),
    /// One byte per texel for `R8`, `Alpha8` or `Luminance8`.
    R8(Vec<u8>),
    /// Two bytes per texel for `Rg8` or `LuminanceAlpha8`.
    Rg8(Vec<u8>),
    /// Three bytes per texel plus one trailing pad byte, for opaque `Rgb8`/`Srgb8`.
    Rgb8(Vec<u8>),
    /// Two bytes per texel: RGB565 packed little-endian, alpha always 1. Halves texture RAM
    /// for large opaque diffuse levels; sampling expands it through `read_texel_fmt`.
    Rgb565(Vec<u16>),
}

impl TexelData {
    pub fn byte_size(&self) -> usize {
        match self {
            Self::U8(d) | Self::R8(d) | Self::Rg8(d) | Self::Rgb8(d) => d.len(),
            Self::Rgb565(d) | Self::F16(d) => d.len() * 2,
            Self::F32(d) | Self::Depth(d) => d.len() * 4,
        }
    }

    /// True when the payload stores float texels, which the mip box filter must average in float.
    fn stores_float(&self) -> bool {
        matches!(self, Self::F32(_) | Self::F16(_) | Self::Depth(_))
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
    pub data: TexelData,
}

impl MipLevel {
    /// An allocated slot with no texels: a lower level no `texImage2D` call ever defined.
    fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Vec::new()),
        }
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
            TexelData::Depth(d) => {
                let mut out = Vec::with_capacity(d.len() * 4);
                for v in d {
                    out.extend_from_slice(&[v, v, v, 1.0]);
                }
                TexelData::F32(out)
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
        };
    }

    /// Extra bytes `ensure_writable` allocates when it expands this level to RGBA storage,
    /// or `0` when the payload is already writable.
    pub fn writable_extra_bytes(&self) -> usize {
        let texels = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(self.depth.max(1) as usize);
        let promoted = match &self.data {
            TexelData::U8(_) | TexelData::F32(_) | TexelData::F16(_) => return 0,
            // A compact depth level expands to `F32` RGBA, four floats per texel.
            TexelData::Depth(_) => texels.saturating_mul(16),
            TexelData::R8(_) | TexelData::Rg8(_) | TexelData::Rgb8(_) | TexelData::Rgb565(_) => {
                texels.saturating_mul(4)
            }
        };
        promoted.saturating_sub(self.data.byte_size())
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
    faces: Vec<Vec<MipLevel>>,
    /// Level count fixed by `allocate_storage` (`texStorage2D`), or `None` when mutable.
    immutable_levels: Option<usize>,
}

impl Texture {
    /// Creates an empty texture with `1` face (`Tex2D`) or `6` faces (`CubeMap`).
    pub fn new(target: TextureTarget) -> Self {
        let faces = match target {
            TextureTarget::CubeMap => 6,
            TextureTarget::Tex2D | TextureTarget::Tex2DArray | TextureTarget::Tex3D => 1,
        };
        Self {
            target,
            sampler: SamplerState::default(),
            is_float: false,
            faces: vec![Vec::new(); faces],
            immutable_levels: None,
        }
    }

    /// Total bytes held by all faces and levels.
    pub fn byte_size(&self) -> usize {
        self.faces
            .iter()
            .flatten()
            .map(|l| l.data.byte_size())
            .sum()
    }

    /// Repacks every large opaque diffuse level as RGB565 (2 B/texel). Skips sRGB levels,
    /// normal maps and translucent levels, whose lossless storage sampling depends on.
    pub fn pack_rgb565_diffuse(&mut self) {
        for level in self.faces.iter_mut().flatten() {
            if level.is_srgb() {
                continue;
            }
            let texels = (level.width as usize)
                .saturating_mul(level.height as usize)
                .saturating_mul(level.depth.max(1) as usize);
            if texels < PACK_MIN_TEXELS {
                continue;
            }
            if let Some(packed) = pack_rgb565_level(level) {
                level.data = TexelData::Rgb565(packed);
            }
        }
    }

    /// Dimensions of face 0, level 0, or `(0, 0)` when nothing is allocated.
    pub fn base_dims(&self) -> (u32, u32) {
        match self.faces.first().and_then(|f| f.first()) {
            Some(l) => (l.width, l.height),
            None => (0, 0),
        }
    }

    /// Number of allocated mip levels.
    pub fn mip_count(&self) -> usize {
        self.faces.iter().map(|f| f.len()).max().unwrap_or(0)
    }

    fn expected_faces(&self) -> usize {
        match self.target {
            TextureTarget::CubeMap => 6,
            TextureTarget::Tex2D | TextureTarget::Tex2DArray | TextureTarget::Tex3D => 1,
        }
    }

    fn ensure_faces(&mut self) {
        let expected = self.expected_faces();
        if self.faces.len() < expected {
            self.faces.resize_with(expected, Vec::new);
        }
    }

    /// Allocates a full zeroed mip chain tagged with `internal`, mirroring `texStorage2D`.
    pub fn allocate_storage_fmt(
        &mut self,
        levels: u32,
        width: u32,
        height: u32,
        internal: TexFormat,
    ) -> Result<(), u32> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        let count = levels.max(1);
        if count as usize > MAX_MIP_LEVELS {
            return Err(GL_INVALID_VALUE);
        }
        let is_float = internal.is_float() || internal.is_integer();
        self.is_float = is_float;
        self.ensure_faces();
        self.immutable_levels = Some(count as usize);
        for face in &mut self.faces {
            face.clear();
            for level in 0..count {
                let w = mip_dim(width, level);
                let h = mip_dim(height, level);
                face.push(MipLevel {
                    width: w,
                    height: h,
                    depth: 1,
                    format: internal,
                    data: zeroed_for_format(w, h, 1, internal),
                });
            }
        }
        Ok(())
    }

    /// Allocates a full zeroed mip chain, mirroring `texStorage2D`.
    pub fn allocate_storage(
        &mut self,
        levels: u32,
        width: u32,
        height: u32,
        is_float: bool,
    ) -> Result<(), &'static str> {
        let internal = if is_float {
            TexFormat::Rgba32F
        } else {
            TexFormat::Rgba8
        };
        self.allocate_storage_fmt(levels, width, height, internal)
            .map_err(|_| "invalid texture storage")
    }

    /// Uploads one level of one face, mirroring `texImage2D` / `texSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_2d(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        ty: TexDataType,
        bytes: Option<&[u8]>,
        unpack: UnpackParams,
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        let is_float = format.is_float()
            || format.is_integer()
            || matches!(ty, TexDataType::Float | TexDataType::HalfFloat);
        let data = pack_decoded(
            decode_texels(width, height, format, ty, bytes, unpack),
            format,
            width,
            height,
            1,
        );
        self.is_float = is_float;
        self.ensure_faces();
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let uploaded = MipLevel {
            width,
            height,
            depth: 1,
            format,
            data,
        };
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Replaces a sub-rectangle of an allocated level, mirroring `texSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_2d(
        &mut self,
        face: usize,
        level: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        format: TexFormat,
        ty: TexDataType,
        bytes: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        let (dst_w, dst_h) = match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) => (l.width, l.height),
            None => return Err("mip level not allocated"),
        };
        // GL clips to the level, but a mismatch here is a caller bug worth surfacing.
        if x.checked_add(width).is_none_or(|end| end > dst_w)
            || y.checked_add(height).is_none_or(|end| end > dst_h)
        {
            return Err("sub_image_2d out of bounds");
        }
        let src = decode_texels(width, height, format, ty, Some(bytes), unpack);
        let dest = match self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            Some(l) => l,
            None => return Err("mip level not allocated"),
        };
        dest.ensure_writable();
        blit(&mut dest.data, dst_w, &src, width, (x, y), (width, height));
        Ok(())
    }

    /// Regenerates the mip chain of every face: 2x2 for 2D/cube and each array layer,
    /// 2x2x2 for 3D, down to `1x1` (and `1x1x1` for 3D). A `texStorage` level count caps it.
    pub fn generate_mipmaps(&mut self) {
        let is_3d = self.target == TextureTarget::Tex3D;
        let max_levels = self.immutable_levels.unwrap_or(MAX_MIP_LEVELS);
        for face in self.faces.iter_mut() {
            let (mut w, mut h, mut d, format) = match face.first() {
                Some(l0) if l0.width > 0 && l0.height > 0 => {
                    (l0.width, l0.height, l0.depth.max(1), l0.format)
                }
                _ => continue,
            };
            face.truncate(1);
            loop {
                if face.len() >= max_levels {
                    break;
                }
                let done = w <= 1 && h <= 1 && (!is_3d || d <= 1);
                if done {
                    break;
                }
                let nw = (w / 2).max(1);
                let nh = (h / 2).max(1);
                let nd = if is_3d { (d / 2).max(1) } else { d };
                let data = match face.last() {
                    Some(prev) if is_3d => downsample_3d(prev, nw, nh, nd, format),
                    Some(prev) if d > 1 => downsample_layers(prev, nw, nh, format),
                    Some(prev) => downsample(prev, nw, nh, format),
                    None => break,
                };
                face.push(MipLevel {
                    width: nw,
                    height: nh,
                    depth: nd,
                    format,
                    data,
                });
                w = nw;
                h = nh;
                d = nd;
            }
        }
    }

    /// Installs a single RGBA8 level 0, used by FBO color-attachment readback.
    pub fn set_from_rgba8(&mut self, width: u32, height: u32, rgba: Vec<u8>) {
        let count = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        let mut data = rgba;
        data.resize(count, 0);
        data.truncate(count);
        self.is_float = false;
        self.ensure_faces();
        self.immutable_levels = None;
        if let Some(face) = self.faces.first_mut() {
            *face = vec![MipLevel {
                width,
                height,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8(data),
            }];
        }
    }

    /// Returns `(width, height, rgba8)` of one level, converting float storage to bytes.
    pub fn copy_rgba8(&self, face: usize, level: usize) -> Option<(u32, u32, Vec<u8>)> {
        let l = self.faces.get(face)?.get(level)?;
        let texels = (l.width as usize) * (l.height as usize);
        let mut out = vec![0u8; texels * 4];
        for (i, chunk) in out.chunks_exact_mut(4).enumerate() {
            let rgba = read_level_texel(l, i);
            for (slot, v) in chunk.iter_mut().zip(rgba) {
                *slot = to_u8(v);
            }
        }
        Some((l.width, l.height, out))
    }

    /// Installs one RGBA32F level, mirroring a float `texImage2D` upload.
    pub fn upload_rgba32f(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        let count = (width as usize) * (height as usize) * 4;
        if rgba.len() < count {
            return Err("upload_rgba32f source too short");
        }
        self.store_float_level(face, level, width, height, rgba[..count].to_vec())
    }

    /// Installs one RGBA16F level, encoding each `f32` channel through `f32_to_f16`.
    pub fn upload_rgba16f(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        let count = (width as usize) * (height as usize) * 4;
        if rgba.len() < count {
            return Err("upload_rgba16f source too short");
        }
        let half: Vec<u16> = rgba[..count].iter().map(|v| f32_to_f16(*v)).collect();
        self.store_f16_level(face, level, width, height, half)
    }

    /// Installs one depth level as `[d, d, d, 1]`, so `.r` and `.rgb` both read depth.
    pub fn upload_depth_f32(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: &[f32],
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        let texels = (width as usize) * (height as usize);
        if depth.len() < texels {
            return Err("upload_depth_f32 source too short");
        }
        self.store_depth_level(face, level, width, height, depth[..texels].to_vec())
    }

    /// Validates and installs one compact depth level, sharing `upload_2d`'s slot rules.
    fn store_depth_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: Vec<f32>,
    ) -> Result<(), &'static str> {
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        self.is_float = true;
        self.ensure_faces();
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let uploaded = MipLevel {
            width,
            height,
            depth: 1,
            format: TexFormat::Depth32F,
            data: TexelData::Depth(depth),
        };
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Validates and installs one F32 level, sharing `upload_2d`'s slot rules.
    fn store_float_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: Vec<f32>,
    ) -> Result<(), &'static str> {
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        self.is_float = true;
        self.ensure_faces();
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let uploaded = MipLevel {
            width,
            height,
            depth: 1,
            format: TexFormat::Rgba32F,
            data: TexelData::F32(rgba),
        };
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Validates and installs one F16 level, sharing `upload_2d`'s slot rules.
    fn store_f16_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        half: Vec<u16>,
    ) -> Result<(), &'static str> {
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        self.is_float = true;
        self.ensure_faces();
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let uploaded = MipLevel {
            width,
            height,
            depth: 1,
            format: TexFormat::Rgba16F,
            data: TexelData::F16(half),
        };
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Copies one level as RGBA8 into `out`; false when the level or room is missing.
    pub fn copy_level_rgba8(&self, face: usize, level: usize, out: &mut [u8]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let count = (l.width as usize) * (l.height as usize) * 4;
        if out.len() < count {
            return false;
        }
        for (i, chunk) in out[..count].chunks_exact_mut(4).enumerate() {
            let rgba = read_level_texel(l, i);
            for (slot, v) in chunk.iter_mut().zip(rgba) {
                *slot = to_u8(v);
            }
        }
        true
    }

    /// Copies one level as raw RGBA f32 into `out`; false when the level or room is missing.
    pub fn copy_level_rgba32f(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let count = (l.width as usize) * (l.height as usize) * 4;
        if out.len() < count {
            return false;
        }
        for (i, chunk) in out[..count].chunks_exact_mut(4).enumerate() {
            chunk.copy_from_slice(&read_level_texel(l, i));
        }
        true
    }

    /// Copies the red channel of one level as f32 depth; false when the level or room is missing.
    pub fn copy_level_depth_f32(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let count = (l.width as usize) * (l.height as usize);
        if out.len() < count {
            return false;
        }
        for (i, slot) in out[..count].iter_mut().enumerate() {
            *slot = read_level_texel(l, i)[0];
        }
        true
    }

    /// Copies one level as RGBA8 in top-down FBO plane order; row `r` is level row `h - 1 - r`.
    pub fn copy_level_rgba8_flipped(&self, face: usize, level: usize, out: &mut [u8]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        let count = w * h * 4;
        if out.len() < count {
            return false;
        }
        for row in 0..h {
            let src = (h - 1 - row) * w;
            let dst = row * w * 4;
            for col in 0..w {
                let rgba = read_level_texel(l, src + col);
                let at = dst + col * 4;
                for (slot, v) in out[at..at + 4].iter_mut().zip(rgba) {
                    *slot = to_u8(v);
                }
            }
        }
        true
    }

    /// Copies one level as raw RGBA f32 in top-down plane order; row `r` is level row `h - 1 - r`.
    pub fn copy_level_rgba32f_flipped(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        let count = w * h * 4;
        if out.len() < count {
            return false;
        }
        if count == 0 {
            return true;
        }
        if let TexelData::F16(data) = &l.data {
            let pixels = data.as_chunks::<4>().0;
            let texels = w * h;
            if pixels.len() >= texels {
                let src = &pixels[..texels];
                let dst = &mut out[..count];
                for (dst_row, src_row) in dst.chunks_exact_mut(w * 4).zip(src.chunks_exact(w).rev())
                {
                    for (dst_px, src_px) in dst_row.chunks_exact_mut(4).zip(src_row) {
                        let decoded = f16_to_f32_x4(*src_px).to_f32s();
                        dst_px.copy_from_slice(&decoded);
                    }
                }
                return true;
            }
        }
        for row in 0..h {
            let src = (h - 1 - row) * w;
            let dst = row * w * 4;
            for col in 0..w {
                let at = dst + col * 4;
                out[at..at + 4].copy_from_slice(&read_level_texel(l, src + col));
            }
        }
        true
    }

    /// Copies the red channel of one level as f32 depth in top-down plane order.
    pub fn copy_level_depth_f32_flipped(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        let count = w * h;
        if out.len() < count {
            return false;
        }
        for row in 0..h {
            let src = (h - 1 - row) * w;
            let dst = row * w;
            for col in 0..w {
                out[dst + col] = read_level_texel(l, src + col)[0];
            }
        }
        true
    }

    /// Uploads a top-down RGBA8 plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_2d_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) {
        if width <= MAX_TEXTURE_DIM && height <= MAX_TEXTURE_DIM && level < MAX_MIP_LEVELS {
            let (w, h) = (width as usize, height as usize);
            let row_bytes = w * 4;
            let count = row_bytes * h;
            if rgba.len() >= count {
                let mut reused = false;
                if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
                    let format_ok = l.format == TexFormat::Rgba8 || l.format.is_srgb();
                    if l.width == width && l.height == height && l.depth == 1 && format_ok {
                        if let TexelData::U8(dst) = &mut l.data {
                            if dst.len() == count {
                                if row_bytes != 0 {
                                    let src = &rgba[..count];
                                    for (dst_row, src_row) in dst
                                        .chunks_exact_mut(row_bytes)
                                        .zip(src.chunks_exact(row_bytes).rev())
                                    {
                                        dst_row.copy_from_slice(src_row);
                                    }
                                }
                                reused = true;
                            }
                        }
                    }
                }
                if reused {
                    self.is_float = false;
                    return;
                }
            }
        }
        // An FBO writeback into an sRGB level keeps its tag, or sampling skips the decode.
        let tag = self.srgb_level_tag(face, level);
        let unpack = UnpackParams {
            flip_y: true,
            ..UnpackParams::default()
        };
        let _ = self.upload_2d(
            face,
            level,
            width,
            height,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(rgba),
            unpack,
        );
        self.restore_srgb_tag(face, level, tag);
        // An FBO color attachment must hold expanded RGBA8, never a packed payload.
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            l.ensure_writable();
        }
    }

    /// Uploads a top-down RGBA32F plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_rgba32f_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) {
        let (w, h) = (width as usize, height as usize);
        let count = w * h * 4;
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let mut reused = false;
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if l.width == width
                && l.height == height
                && l.depth == 1
                && l.format == TexFormat::Rgba32F
            {
                if let TexelData::F32(dst) = &mut l.data {
                    if dst.len() == count {
                        for row in 0..h {
                            let src = (h - 1 - row) * w * 4;
                            let dst_row = row * w * 4;
                            dst[dst_row..dst_row + w * 4].copy_from_slice(&rgba[src..src + w * 4]);
                        }
                        reused = true;
                    }
                }
            }
        }
        if reused {
            self.is_float = true;
            return;
        }
        let mut flipped = Vec::with_capacity(count);
        for row in 0..h {
            let src = (h - 1 - row) * w * 4;
            flipped.extend_from_slice(&rgba[src..src + w * 4]);
        }
        let _ = self.store_float_level(face, level, width, height, flipped);
    }

    /// Uploads a top-down RGBA16F plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_rgba16f_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) {
        let (w, h) = (width as usize, height as usize);
        let count = w * h * 4;
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let mut reused = false;
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if l.width == width
                && l.height == height
                && l.depth == 1
                && l.format == TexFormat::Rgba16F
            {
                if let TexelData::F16(dst) = &mut l.data {
                    if dst.len() == count {
                        encode_f16_flipped(dst, rgba, w, h);
                        reused = true;
                    }
                }
            }
        }
        if reused {
            self.is_float = true;
            return;
        }
        self.upload_rgba16f_flipped_alloc(face, level, width, height, w, h, rgba);
    }

    /// Cold first-upload path for [`upload_rgba16f_flipped`], kept out of the reuse path.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn upload_rgba16f_flipped_alloc(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        w: usize,
        h: usize,
        rgba: &[f32],
    ) {
        let count = w * h * 4;
        let mut half = Vec::with_capacity(count);
        for row in 0..h {
            let src = (h - 1 - row) * w * 4;
            for chunk in rgba[src..src + w * 4].chunks_exact(4) {
                let h4 = f32_to_f16_x4([chunk[0], chunk[1], chunk[2], chunk[3]]);
                half.extend_from_slice(&h4);
            }
        }
        let _ = self.store_f16_level(face, level, width, height, half);
    }

    /// Uploads a top-down depth plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_depth_f32_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: &[f32],
    ) {
        let (w, h) = (width as usize, height as usize);
        let texels = w * h;
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || depth.len() < texels {
            return;
        }
        let mut reused = false;
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if l.width == width
                && l.height == height
                && l.depth == 1
                && l.format == TexFormat::Depth32F
            {
                if let TexelData::Depth(dst) = &mut l.data {
                    if dst.len() == texels {
                        for row in 0..h {
                            let src = (h - 1 - row) * w;
                            let dst_row = row * w;
                            dst[dst_row..dst_row + w].copy_from_slice(&depth[src..src + w]);
                        }
                        reused = true;
                    }
                }
            }
        }
        if reused {
            self.is_float = true;
            return;
        }
        let mut flipped = Vec::with_capacity(texels);
        for row in 0..h {
            let src = (h - 1 - row) * w;
            flipped.extend_from_slice(&depth[src..src + w]);
        }
        let _ = self.store_depth_level(face, level, width, height, flipped);
    }

    /// Uploads one level of one face from a client pixel array, mirroring `texImage2D`.
    /// `src_format` is the client `format` enum, so a `RED`/`RG` source expands to RGBA per
    /// GLES 3.0 §3.8.3 instead of being read as four channels. The buffer must be long enough.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_2d_src(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        internal: TexFormat,
        src_format: u32,
        ty: TexDataType,
        data: Option<&[u8]>,
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        self.upload_src(
            face, level, width, height, 1, internal, src, ty, data, unpack, false,
        )
    }

    /// Replaces a sub-rectangle from a client pixel array, mirroring `texSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_2d_src(
        &mut self,
        face: usize,
        level: usize,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        src_format: u32,
        ty: TexDataType,
        data: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        let (dst_w, dst_h, internal) = match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => (l.width, l.height, l.format),
            _ => return Err(GL_INVALID_VALUE),
        };
        if x.checked_add(w).is_none_or(|end| end > dst_w)
            || y.checked_add(h).is_none_or(|end| end > dst_h)
        {
            return Err(GL_INVALID_VALUE);
        }
        let decoded =
            decode_src_texels(w, h, 1, src, ty, internal, Some(data), unpack, true, false)?;
        let dest = match self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            Some(l) => l,
            None => return Err(GL_INVALID_VALUE),
        };
        dest.ensure_writable();
        blit(&mut dest.data, dst_w, &decoded, w, (x, y), (w, h));
        Ok(())
    }

    /// Uploads one 3D level, honoring `UNPACK_IMAGE_HEIGHT` and `UNPACK_SKIP_IMAGES`.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_3d(
        &mut self,
        level: usize,
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        src_format: u32,
        ty: TexDataType,
        data: Option<&[u8]>,
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        self.upload_src(
            0,
            level,
            width,
            height,
            depth.max(1),
            internal,
            src,
            ty,
            data,
            unpack,
            true,
        )
    }

    /// Replaces a sub-box of a 3D level, mirroring `texSubImage3D`.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_3d(
        &mut self,
        level: usize,
        x: u32,
        y: u32,
        z: u32,
        w: u32,
        h: u32,
        d: u32,
        src_format: u32,
        ty: TexDataType,
        data: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        let (dst_w, dst_h, dst_d, internal) = match self.faces.first().and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => (l.width, l.height, l.depth.max(1), l.format),
            _ => return Err(GL_INVALID_VALUE),
        };
        if x.checked_add(w).is_none_or(|end| end > dst_w)
            || y.checked_add(h).is_none_or(|end| end > dst_h)
            || z.checked_add(d).is_none_or(|end| end > dst_d)
        {
            return Err(GL_INVALID_VALUE);
        }
        let decoded =
            decode_src_texels(w, h, d, src, ty, internal, Some(data), unpack, true, true)?;
        let Some(l) = self.faces.first_mut().and_then(|l| l.get_mut(level)) else {
            return Err(GL_INVALID_VALUE);
        };
        l.ensure_writable();
        let stride = dst_w as usize;
        for image in 0..d as usize {
            for row in 0..h as usize {
                for col in 0..w as usize {
                    let rgba = read_texel(&decoded, (image * h as usize + row) * w as usize + col);
                    let index = ((z as usize + image) * dst_h as usize + y as usize + row) * stride
                        + x as usize
                        + col;
                    write_texel(&mut l.data, index, rgba);
                }
            }
        }
        Ok(())
    }

    /// Allocates a zeroed 3D mip chain, mirroring `texStorage3D`.
    pub fn storage_3d(
        &mut self,
        levels: u32,
        internal: TexFormat,
        width: u32,
        height: u32,
        depth: u32,
    ) -> Result<(), u32> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || depth > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        let count = levels.max(1);
        // An array's layer count is not mipmapped, so only its image size bounds the levels.
        let max_dim = if self.target == TextureTarget::Tex2DArray {
            width.max(height)
        } else {
            width.max(height).max(depth)
        };
        if count as usize > MAX_MIP_LEVELS || count as usize > max_mip_levels(max_dim) {
            return Err(GL_INVALID_VALUE);
        }
        let is_float = internal.is_float() || internal.is_integer();
        let is_3d = self.target == TextureTarget::Tex3D;
        self.is_float = is_float;
        self.ensure_faces();
        self.immutable_levels = Some(count as usize);
        let Some(face) = self.faces.first_mut() else {
            return Err(GL_INVALID_VALUE);
        };
        face.clear();
        for level in 0..count {
            let w = mip_dim(width, level);
            let h = mip_dim(height, level);
            // Only a 3D texture halves z; a 2D array keeps every layer at every level.
            let d = if is_3d { mip_dim(depth, level) } else { depth };
            face.push(MipLevel {
                width: w,
                height: h,
                depth: d,
                format: internal,
                data: zeroed_for_format(w, h, d, internal),
            });
        }
        Ok(())
    }

    /// Shared storage step for `upload_2d_src` and `upload_3d`. `is_3d` decides whether
    /// `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT` apply, since ES 3.0 ignores them for 2D.
    #[allow(clippy::too_many_arguments)]
    fn upload_src(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        src: SrcFormat,
        ty: TexDataType,
        data: Option<&[u8]>,
        unpack: UnpackParams,
        is_3d: bool,
    ) -> Result<(), u32> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || depth > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        if face >= self.expected_faces() || level >= MAX_MIP_LEVELS {
            return Err(GL_INVALID_VALUE);
        }
        // A plain top-down RGBA upload needs no decode at all: one contiguous copy.
        if depth == 1 {
            if let Some(decoded) =
                direct_upload(width, height, internal, src, ty, data, unpack, is_3d)
            {
                return self.store_level(face, level, width, height, depth, internal, ty, decoded);
            }
        }
        let decoded = decode_src_texels(
            width, height, depth, src, ty, internal, data, unpack, true, is_3d,
        )?;
        self.store_level(face, level, width, height, depth, internal, ty, decoded)
    }

    /// Installs one decoded level and the storage flags every upload entry point sets.
    #[allow(clippy::too_many_arguments)]
    fn store_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        ty: TexDataType,
        decoded: TexelData,
    ) -> Result<(), u32> {
        self.is_float = internal.is_float()
            || internal.is_integer()
            || matches!(ty, TexDataType::Float | TexDataType::HalfFloat);
        self.ensure_faces();
        let Some(levels) = self.faces.get_mut(face) else {
            return Err(GL_INVALID_VALUE);
        };
        ensure_levels(levels, level);
        let uploaded = MipLevel {
            width,
            height,
            depth: depth.max(1),
            format: internal,
            data: pack_decoded(decoded, internal, width, height, depth),
        };
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Copies one array layer as RGBA8 in top-down plane order.
    pub fn copy_layer_rgba8_flipped(&self, level: usize, layer: usize, out: &mut [u8]) -> bool {
        let Some(l) = self.faces.first().and_then(|f| f.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        if w == 0 || h == 0 || layer >= l.depth.max(1) as usize || out.len() < w * h * 4 {
            return false;
        }
        let base = layer * w * h;
        for row in 0..h {
            let src = (h - 1 - row) * w;
            let dst = row * w * 4;
            for col in 0..w {
                let rgba = read_level_texel(l, base + src + col);
                let at = dst + col * 4;
                for (slot, v) in out[at..at + 4].iter_mut().zip(rgba) {
                    *slot = to_u8(v);
                }
            }
        }
        true
    }

    /// Uploads a top-down RGBA8 plane into one array layer.
    pub fn upload_layer_rgba8_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) {
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || rgba.len() < (w * h * 4) as usize {
            return;
        }
        let count = (w * h) as usize;
        let mut flipped = Vec::with_capacity(count * 4);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize * 4;
            flipped.extend_from_slice(&rgba[src..src + w as usize * 4]);
        }
        // An FBO writeback into an sRGB level keeps its tag, or sampling skips the decode.
        let format = self.srgb_level_tag(0, level).unwrap_or(TexFormat::Rgba8);
        self.store_layer(level, layer, w, h, format, TexelData::U8(flipped));
    }

    /// The sRGB format an existing level carries, which an RGBA8 writeback must preserve.
    fn srgb_level_tag(&self, face: usize, level: usize) -> Option<TexFormat> {
        self.level_format(face, level).filter(|f| f.is_srgb())
    }

    /// Restores the sRGB tag on a level just rewritten with sRGB-encoded RGBA8 bytes.
    fn restore_srgb_tag(&mut self, face: usize, level: usize, tag: Option<TexFormat>) {
        let Some(tag) = tag else { return };
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            l.format = tag;
        }
    }

    /// Copies one array layer as raw RGBA f32 in top-down plane order.
    pub fn copy_layer_rgba32f_flipped(&self, level: usize, layer: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.first().and_then(|f| f.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        if w == 0 || h == 0 || layer >= l.depth.max(1) as usize || out.len() < w * h * 4 {
            return false;
        }
        let base = layer * w * h;
        for row in 0..h {
            let src = (h - 1 - row) * w;
            let dst = row * w * 4;
            for col in 0..w {
                let at = dst + col * 4;
                out[at..at + 4].copy_from_slice(&read_level_texel(l, base + src + col));
            }
        }
        true
    }

    /// Uploads a top-down RGBA32F plane into one array layer.
    pub fn upload_layer_rgba32f_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        rgba: &[f32],
    ) {
        let count = (w as usize) * (h as usize) * 4;
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let mut flipped = Vec::with_capacity(count);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize * 4;
            flipped.extend_from_slice(&rgba[src..src + w as usize * 4]);
        }
        self.store_layer(
            level,
            layer,
            w,
            h,
            TexFormat::Rgba32F,
            TexelData::F32(flipped),
        );
    }

    /// Uploads a top-down RGBA16F plane into one array layer.
    pub fn upload_layer_rgba16f_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        rgba: &[f32],
    ) {
        let count = (w as usize) * (h as usize) * 4;
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let mut half = Vec::with_capacity(count);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize * 4;
            half.extend(
                rgba[src..src + w as usize * 4]
                    .iter()
                    .map(|v| f32_to_f16(*v)),
            );
        }
        self.store_layer(level, layer, w, h, TexFormat::Rgba16F, TexelData::F16(half));
    }

    /// Copies one array layer's red channel as f32 depth in top-down plane order.
    pub fn copy_layer_depth_f32_flipped(
        &self,
        level: usize,
        layer: usize,
        out: &mut [f32],
    ) -> bool {
        let Some(l) = self.faces.first().and_then(|f| f.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        if w == 0 || h == 0 || layer >= l.depth.max(1) as usize || out.len() < w * h {
            return false;
        }
        let base = layer * w * h;
        for row in 0..h {
            let src = (h - 1 - row) * w;
            let dst = row * w;
            for col in 0..w {
                out[dst + col] = read_level_texel(l, base + src + col)[0];
            }
        }
        true
    }

    /// Uploads a top-down depth plane into one array layer as `[d, d, d, 1]`.
    pub fn upload_layer_depth_f32_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        depth: &[f32],
    ) {
        let texels = (w as usize) * (h as usize);
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || depth.len() < texels {
            return;
        }
        let mut flipped = Vec::with_capacity(texels);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize;
            flipped.extend_from_slice(&depth[src..src + w as usize]);
        }
        self.store_layer(
            level,
            layer,
            w,
            h,
            TexFormat::Depth32F,
            TexelData::Depth(flipped),
        );
    }

    /// Writes one flipped plane into a layer, growing the level to hold `layer + 1` images.
    fn store_layer(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        format: TexFormat,
        plane: TexelData,
    ) {
        if level >= MAX_MIP_LEVELS {
            return;
        }
        self.ensure_faces();
        let Some(levels) = self.faces.first_mut() else {
            return;
        };
        ensure_levels(levels, level);
        if levels.len() <= level {
            levels.push(MipLevel::empty());
        }
        let depth = (layer + 1) as u32;
        let Some(slot) = levels.get_mut(level) else {
            return;
        };
        if slot.width != w || slot.height != h || slot.depth < depth {
            *slot = MipLevel {
                width: w,
                height: h,
                depth,
                format,
                data: zeroed_for_format(w, h, depth, format),
            };
        }
        slot.ensure_writable();
        let base = layer * (w as usize) * (h as usize);
        for i in 0..(w as usize) * (h as usize) {
            write_texel(&mut slot.data, base + i, read_texel(&plane, i));
        }
        let data = core::mem::replace(&mut slot.data, TexelData::U8(Vec::new()));
        slot.data = pack_decoded(data, format, w, h, depth);
    }

    /// Bytes an RGBA upload of `width x height` needs: four channels of 1 or 4 bytes.
    pub fn estimate_upload_bytes(width: u32, height: u32, is_float: bool) -> usize {
        let texels = (width as usize).saturating_mul(height as usize);
        texels
            .saturating_mul(4)
            .saturating_mul(if is_float { 4 } else { 1 })
    }

    /// Bytes one stored texel occupies, exactly as `decode_src_texels` allocates it.
    pub fn storage_bytes_per_texel(internal: TexFormat, src_format: u32, ty: TexDataType) -> usize {
        if internal == TexFormat::Rgba16F {
            return 8;
        }
        let integer_src = is_integer_client_format(src_format);
        if decode_stores_f32(internal, integer_src, ty) {
            16
        } else {
            4
        }
    }

    /// Stored bytes one uploaded level of `internal` holds after the decoder packs it.
    pub fn estimate_stored_bytes(
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        src_format: u32,
        ty: TexDataType,
    ) -> usize {
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth.max(1) as usize);
        if internal.is_depth() {
            return texels.saturating_mul(4);
        }
        if internal == TexFormat::Rgba16F {
            return texels.saturating_mul(8);
        }
        if decode_stores_f32(internal, is_integer_client_format(src_format), ty) {
            return texels.saturating_mul(16);
        }
        stored_level_bytes(internal, texels)
    }

    /// Stored bytes a zeroed level of `internal` holds, matching `allocate_storage_fmt`.
    pub fn estimate_storage_level_bytes(
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
    ) -> usize {
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth.max(1) as usize);
        stored_level_bytes(internal, texels)
    }

    /// Bytes a full box-filtered chain would add below the base level of every face. A
    /// `texStorage` level count caps the chain, so `generate_mipmaps` can never exceed it.
    pub fn estimate_mipmap_delta_bytes(&self) -> usize {
        let is_3d = self.target == TextureTarget::Tex3D;
        let max_levels = self.immutable_levels.unwrap_or(MAX_MIP_LEVELS);
        let mut total = 0usize;
        for face in &self.faces {
            let Some(base) = face.first() else { continue };
            let format = base.format;
            let (mut w, mut h, mut d) = (base.width, base.height, base.depth.max(1));
            let mut level = 1usize;
            loop {
                let done = w <= 1 && h <= 1 && (!is_3d || d <= 1);
                if done || level >= max_levels {
                    break;
                }
                level += 1;
                w = (w / 2).max(1);
                h = (h / 2).max(1);
                if is_3d {
                    d = (d / 2).max(1);
                }
                let texels = (w as usize)
                    .saturating_mul(h as usize)
                    .saturating_mul(d as usize);
                total = total.saturating_add(stored_level_bytes(format, texels));
            }
        }
        total
    }

    /// Bytes held by one level, or `0` when it is not allocated.
    pub fn level_bytes(&self, face: usize, level: usize) -> usize {
        match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) => l.data.byte_size(),
            None => 0,
        }
    }

    /// Extra bytes a partial write would retain by expanding one level to RGBA storage.
    pub fn level_writable_extra_bytes(&self, face: usize, level: usize) -> usize {
        self.faces
            .get(face)
            .and_then(|l| l.get(level))
            .map_or(0, MipLevel::writable_extra_bytes)
    }

    /// Float storage flag of one level, or `None` when it is not allocated.
    pub fn level_is_float(&self, face: usize, level: usize) -> Option<bool> {
        self.faces
            .get(face)
            .and_then(|l| l.get(level))
            .map(|l| l.data.stores_float())
    }

    /// Internal format of one allocated, non-empty level, or `None` when it has no texels.
    pub fn level_format(&self, face: usize, level: usize) -> Option<TexFormat> {
        self.faces
            .get(face)?
            .get(level)
            .filter(|l| l.width > 0 && l.height > 0)
            .map(|l| l.format)
    }

    /// True when one level stores `f32` texels (16 B each) rather than `u8` texels (4 B).
    pub fn is_float_or_int_level(&self, face: usize, level: usize) -> bool {
        self.faces
            .get(face)
            .and_then(|l| l.get(level))
            .is_some_and(|l| l.data.stores_float())
    }

    /// True when `face` holds an allocated level at `level`.
    pub fn has_level(&self, face: usize, level: usize) -> bool {
        self.faces.get(face).is_some_and(|l| level < l.len())
    }

    /// Stored dimensions of `face` at `level`, or `None` when the slot is missing or empty.
    pub fn level_dims(&self, face: usize, level: usize) -> Option<(u32, u32)> {
        let lv = self.faces.get(face)?.get(level)?;
        (lv.width > 0 && lv.height > 0).then_some((lv.width, lv.height))
    }

    /// Images stored by `face` at `level`: layers for a 2D array, depth for 3D, else `0`.
    pub fn level_depth(&self, face: usize, level: usize) -> u32 {
        match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => l.depth.max(1),
            _ => 0,
        }
    }

    /// True when face 0 holds a level 0 with texels; an empty or `0x0` slot is incomplete.
    fn has_base_texels(&self) -> bool {
        self.faces
            .first()
            .and_then(|f| f.first())
            .is_some_and(|l| l.width > 0 && l.height > 0)
    }

    /// True when the texture is complete for sampling, mirroring GL texture completeness.
    pub fn is_complete(&self, webgl2: bool) -> bool {
        self.is_complete_with_sampler(&self.sampler, webgl2)
    }

    /// `is_complete` judged with `sampler`, which is the bound sampler object when one is set.
    pub fn is_complete_with_sampler(&self, sampler: &SamplerState, webgl2: bool) -> bool {
        let faces = self.expected_faces();
        if self.faces.len() < faces {
            return false;
        }
        let base = sampler.base_level;
        let Some(first) = self.faces.first().and_then(|f| f.get(base)) else {
            return false;
        };
        let (w, h) = (first.width, first.height);
        if w == 0 || h == 0 {
            return false;
        }
        // Every face must carry the same base size; a cube map also needs it square.
        for face in 1..faces {
            match self.faces.get(face).and_then(|f| f.get(base)) {
                Some(l) if l.width == w && l.height == h => {}
                _ => return false,
            }
        }
        if self.target == TextureTarget::CubeMap && w != h {
            return false;
        }
        if sampler.mip_filter != MipFilterMode::None
            && !self.mip_chain_complete(faces, base, w, h, sampler)
        {
            return false;
        }
        if !webgl2 && !(w.is_power_of_two() && h.is_power_of_two()) {
            let clamped =
                sampler.wrap_s == WrapMode::ClampToEdge && sampler.wrap_t == WrapMode::ClampToEdge;
            if sampler.mip_filter != MipFilterMode::None || !clamped {
                return false;
            }
        }
        true
    }

    /// True when every face carries a matching square level 0, mirroring cube completeness.
    pub fn is_cube_complete(&self) -> bool {
        if self.target != TextureTarget::CubeMap || self.faces.len() < 6 {
            return false;
        }
        let Some(first) = self.faces.first().and_then(|f| f.first()) else {
            return false;
        };
        let (w, h) = (first.width, first.height);
        if w == 0 || h == 0 || w != h {
            return false;
        }
        // Formats collapse to the stored texel type: float-backed and 8-bit storage differ.
        let float = first.data.stores_float();
        self.faces.iter().take(6).all(|face| match face.first() {
            Some(l) => l.width == w && l.height == h && l.data.stores_float() == float,
            None => false,
        })
    }

    /// Last level completeness requires, `q = min(p, max_level)` per ES 3.0 §3.8.13.
    fn last_required_level(
        &self,
        base: usize,
        width: u32,
        height: u32,
        sampler: &SamplerState,
    ) -> usize {
        let p = match self.immutable_levels {
            // Immutable storage fixes `p` at `levels - 1`, which also caps `max_level`.
            Some(levels) => levels.saturating_sub(1),
            None => base + width.max(height).max(1).ilog2() as usize,
        };
        p.min(sampler.max_level).max(base)
    }

    /// True when every face holds the levels `base..=q` the sampler requires.
    fn mip_chain_complete(
        &self,
        faces: usize,
        base: usize,
        width: u32,
        height: u32,
        sampler: &SamplerState,
    ) -> bool {
        let last = self.last_required_level(base, width, height, sampler);
        let (mut w, mut h) = (width, height);
        let mut level = base;
        while level < last {
            level += 1;
            w = (w / 2).max(1);
            h = (h / 2).max(1);
            for face in 0..faces {
                match self.faces.get(face).and_then(|f| f.get(level)) {
                    Some(l) if l.width == w && l.height == h => {}
                    _ => return false,
                }
            }
        }
        true
    }

    /// Dimensions of `face` at the sampler's base level, or `(0, 0)` when absent.
    fn sampled_base_dims(&self, face: usize, state: &SamplerState) -> (u32, u32) {
        let Some(levels) = self.faces.get(face) else {
            return (0, 0);
        };
        let base = state.level_range(levels.len()).0;
        match levels.get(base) {
            Some(l) => (l.width, l.height),
            None => (0, 0),
        }
    }

    /// The sampler's reachable level slice of `face` plus its base dimensions.
    fn level_window(&self, face: usize, state: &SamplerState) -> Option<(&[MipLevel], (u32, u32))> {
        let levels = self.faces.get(face).filter(|l| !l.is_empty())?;
        // The default sampler reaches the whole chain; skip the clamp math and range `get`.
        let last = levels.len() - 1;
        let window = if state.base_level == 0 && state.max_level >= last {
            levels
        } else {
            let (base, max) = state.level_range(levels.len());
            // `level_range` always yields a valid non-empty window; `get` keeps the range slice
            // panic path out of the hot samplers.
            levels.get(base..=max)?
        };
        let l = window.first()?;
        Some((window, (l.width, l.height)))
    }
    /// Samples face 0 with one uniform 2x2 quad LOD derived from `u`/`v` derivatives.
    #[inline(always)]
    pub fn sample_2d(&self, state: &SamplerState, u: Lane4, v: Lane4) -> [Lane4; 4] {
        let Some(levels) = self.faces.first().filter(|f| !f.is_empty()) else {
            return opaque_black();
        };
        let (base, max) = state.level_range(levels.len());
        let window = &levels[base..=max];
        let (w, h) = (window[0].width, window[0].height);
        if w == 0 || h == 0 {
            return opaque_black();
        }
        let us = u.to_f32s();
        let vs = v.to_f32s();
        // Without a mip filter only the base level is reachable, so no LOD is needed.
        if state.mip_filter == MipFilterMode::None {
            return sample_level0_quad(&window[0], us, vs, state, w, h);
        }
        // A single-level window clamps every LOD to 0, so skip the log2 as well.
        if window.len() <= 1 {
            return sample_single_level_quad(&window[0], us, vs, state, w, h);
        }
        // Hardware samples a 2x2 quad at one LOD; never fall back to per-lane mip selection.
        let lod = state.implicit_lod(u, v, w, h);
        sample_levels_quad(window, us, vs, state, lod)
    }

    /// Samples face 0 at an explicit per-lane mip level.
    #[inline(never)]
    pub fn sample_2d_lod(
        &self,
        state: &SamplerState,
        u: Lane4,
        v: Lane4,
        lod: Lane4,
    ) -> [Lane4; 4] {
        let Some(levels) = self.faces.first().filter(|f| !f.is_empty()) else {
            return opaque_black();
        };
        let (base, max) = state.level_range(levels.len());
        let Some(window) = levels.get(base..=max) else {
            return opaque_black();
        };
        let Some(first) = window.first() else {
            return opaque_black();
        };
        let l0 = state.clamp_lod(lane_f32(lod, 0));
        let l1 = state.clamp_lod(lane_f32(lod, 1));
        let l2 = state.clamp_lod(lane_f32(lod, 2));
        let l3 = state.clamp_lod(lane_f32(lod, 3));
        // A non-finite or non-positive LOD selects the mag filter, as in `sample_face_lod`.
        let mag = |l: f32| !l.is_finite() || l <= 0.0;
        let (m0, m1, m2, m3) = (mag(l0), mag(l1), mag(l2), mag(l3));
        if m0 && m1 && m2 && m3 {
            let filter = state.mag_filter;
            return sample_level_lanes(first, u, v, filter, state.wrap_s, state.wrap_t);
        }
        if m0 || m1 || m2 || m3 {
            return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
        }
        let max_level = window.len().saturating_sub(1);
        let max_f = max_level as f32;
        let (c0, c1, c2, c3) = (l0.min(max_f), l1.min(max_f), l2.min(max_f), l3.min(max_f));
        match state.mip_filter {
            MipFilterMode::None => {
                sample_level_lanes(first, u, v, state.min_filter, state.wrap_s, state.wrap_t)
            }
            MipFilterMode::Nearest => {
                let i0 = nearest_level(c0, max_level);
                let i1 = nearest_level(c1, max_level);
                let i2 = nearest_level(c2, max_level);
                let i3 = nearest_level(c3, max_level);
                if i0 != i1 || i0 != i2 || i0 != i3 {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                }
                let Some(level) = window.get(i0) else {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                };
                let filter = state.min_filter;
                sample_level_lanes(level, u, v, filter, state.wrap_s, state.wrap_t)
            }
            MipFilterMode::Linear => {
                let lo0 = (c0.floor() as usize).min(max_level);
                let lo1 = (c1.floor() as usize).min(max_level);
                let lo2 = (c2.floor() as usize).min(max_level);
                let lo3 = (c3.floor() as usize).min(max_level);
                if lo0 != lo1 || lo0 != lo2 || lo0 != lo3 {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                }
                let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
                let filter = state.min_filter;
                let Some(level) = window.get(lo0) else {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                };
                let hi = (lo0 + 1).min(max_level);
                if hi == lo0 {
                    return sample_level_lanes(level, u, v, filter, wrap_s, wrap_t);
                }
                let Some(high) = window.get(hi) else {
                    return sample_level_lanes(level, u, v, filter, wrap_s, wrap_t);
                };
                let lo_f = lo0 as f32;
                let f = Lane4::from_f32s(c0 - lo_f, c1 - lo_f, c2 - lo_f, c3 - lo_f);
                sample_level_lanes_blend(level, high, u, v, filter, wrap_s, wrap_t, f)
            }
        }
    }

    /// Per-lane `sample_face_lod`, used only when a quad straddles a mip boundary.
    #[inline(never)]
    fn sample_lanes_lod(
        &self,
        u: [f32; 4],
        v: [f32; 4],
        lod: [f32; 4],
        state: &SamplerState,
    ) -> [Lane4; 4] {
        sample_lanes_lod_impl(self, u, v, lod, state)
    }

    /// Samples a cube map with the GL ES 2.0 major-axis face selection table.
    pub fn sample_cube(&self, state: &SamplerState, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        if self.faces.len() < 6 || !self.has_base_texels() {
            return opaque_black();
        }
        let (face, s, t) = cube_face_quad(x, y, z);
        let faces = face.to_f32s().map(|f| f as usize);
        let ss = s.to_f32s();
        let ts = t.to_f32s();
        // A quad that stays on one face (>95% on spheres and skyboxes) samples 4-wide.
        if faces[0] == faces[1] && faces[0] == faces[2] && faces[0] == faces[3] {
            if let Some((window, dims)) = self.level_window(faces[0], state) {
                return sample_cube_face_quad(window, dims, state, ss, ts);
            }
        }
        self.sample_cube_cross_face(state, faces, ss, ts)
    }

    /// Cross-face and non-POT cube quads: scalar per-lane sampling, kept out of the
    /// same-face fast path's frame.
    #[cold]
    #[inline(never)]
    fn sample_cube_cross_face(
        &self,
        state: &SamplerState,
        faces: [usize; 4],
        ss: [f32; 4],
        ts: [f32; 4],
    ) -> [Lane4; 4] {
        // Without a mip filter the base level is the only one, and `rho <= 1` selects the
        // mag filter, so neither derivatives nor `log2` are needed.
        if state.mip_filter == MipFilterMode::None {
            return sample_cube_cross_base_quad(self, state, &faces, &ss, &ts);
        }
        let (w, h) = self.sampled_base_dims(0, state);
        sample_cube_cross_lod_quad(self, state, &faces, &ss, &ts, w, h, true)
    }

    /// Samples one cube quad straight into quad `q` of `out`, avoiding a color array.
    /// The caller has verified that `self` holds a complete, non-empty cube map.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_cube_quad_into(
        &self,
        state: &SamplerState,
        x: Lane4,
        y: Lane4,
        z: Lane4,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        let (face, s, t) = cube_face_quad(x, y, z);
        let f0f = lane0_f32(face);
        // A quad that stays on one face (>95% on spheres and skyboxes) samples 4-wide.
        if face.eq(Lane4::splat_f32(f0f)).mask_all() {
            let f0 = cube_face_index(face);
            if let Some((window, dims)) = self.level_window(f0, state) {
                sample_cube_face_quad_into(window, dims, state, s, t, out, q);
                return;
            }
        }
        sample_cube_cross_face_into(self, state, x, y, z, out, q);
    }

    /// Samples one cube quad at an explicit per-lane LOD straight into quad `q` of `out`.
    /// The quad's direction lanes are read from the batch pointers so the signature carries
    /// no vector parameters and the fallback can reload them after the fast-path call.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_cube_lod_quad_into(
        &self,
        state: &SamplerState,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        let q = q & 3;
        let (face, s, t) = cube_face_quad(x.0[q], y.0[q], z.0[q]);
        let f0f = lane0_f32(face);
        // A quad that stays on one face samples 4-wide, as the non-LOD cube path does.
        if face.eq(Lane4::splat_f32(f0f)).mask_all() {
            let f0 = cube_face_index(face);
            if let Some((window, _)) = self.level_window(f0, state) {
                if sample_cube_face_lod_into(window, state, &s, &t, lod, q, out) {
                    return;
                }
            }
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            if sample_cube_cross_lod_into(self, state, face, &s, &t, lod, q, out) {
                return;
            }
            sample_cube_lod_fallback_into(self, state, x, y, z, lod, out, q);
            return;
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if sample_cube_cross_lod_into(self, state, face, &s, &t, lod, q, out) {
            return;
        }
        sample_cube_lod_fallback_into(self, state, x, y, z, lod, out, q);
    }

    /// Unfiltered integer texel fetch at `(x, y)` and mip `lod`; out-of-range texels read
    /// `[0, 0, 0, 0]` per ES 3.0 §8.9.2, matching the batched 16-lane fetch.
    pub fn texel_fetch_2d(&self, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        let levels = match self.faces.first() {
            Some(l) if !l.is_empty() => l,
            _ => return opaque_black(),
        };
        if lod.eq(Lane4::zero()).mask_all() {
            if let Some(level) = levels.first() {
                let w = level.width as usize;
                let h = level.height as usize;
                let count = w.saturating_mul(h);
                match &level.data {
                    TexelData::F32(data) if !level.is_srgb() && count != 0 => {
                        if let Some(pixels) = data.as_chunks::<4>().0.get(..count) {
                            return texel_fetch_f32_quad(pixels, w, h, x, y);
                        }
                    }
                    TexelData::U8(bytes) if count != 0 => {
                        if let Some(pixels) = bytes.as_chunks::<4>().0.get(..count) {
                            return if level.is_srgb() {
                                texel_fetch_srgb_u8_quad(pixels, w, h, x, y)
                            } else {
                                texel_fetch_u8_quad(pixels, w, h, x, y)
                            };
                        }
                    }
                    _ => {}
                }
            }
        }
        let xs = x.to_f32s();
        let ys = y.to_f32s();
        let ls = lod.to_f32s();
        let mut px = [Lane4::zero(); 4];
        for lane in 0..4 {
            let idx = if ls[lane].is_finite() {
                (round_nonneg(ls[lane]) as usize).min(levels.len() - 1)
            } else {
                0
            };
            let Some(level) = levels.get(idx) else {
                continue;
            };
            let (xi, yi) = (xs[lane] as i64, ys[lane] as i64);
            if xi < 0 || yi < 0 || xi >= level.width as i64 || yi >= level.height as i64 {
                continue;
            }
            px[lane] =
                read_level_srgb_lane(level, yi as usize * level.width as usize + xi as usize);
        }
        Lane4::transpose4(px)
    }

    /// Dimensions of face 0 at mip `lod`, clamped to the allocated range.
    pub fn size_at_lod(&self, lod: i32) -> (f32, f32) {
        let levels = match self.faces.first() {
            Some(l) if !l.is_empty() => l,
            _ => return (0.0, 0.0),
        };
        let idx = (lod.max(0) as usize).min(levels.len() - 1);
        match levels.get(idx) {
            Some(l) => (l.width as f32, l.height as f32),
            None => (0.0, 0.0),
        }
    }

    fn sample_face_lod(
        &self,
        face: usize,
        s: f32,
        t: f32,
        lod: f32,
        state: &SamplerState,
    ) -> [f32; 4] {
        let levels = match self.faces.get(face) {
            Some(l) if !l.is_empty() => l,
            _ => return [0.0, 0.0, 0.0, 1.0],
        };
        let (base, max) = state.level_range(levels.len());
        let lod = if lod.is_finite() {
            state.clamp_lod(lod).max(0.0)
        } else {
            0.0
        };
        let Some(base_level) = levels.get(base) else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        if lod <= 0.0 {
            return sample_level(
                base_level,
                s,
                t,
                state.mag_filter,
                state.wrap_s,
                state.wrap_t,
            );
        }
        // The LOD is measured from `base_level`, matching `glTexParameteri` semantics.
        let last = max - base;
        let lod = lod.min(last as f32);
        match state.mip_filter {
            MipFilterMode::None => sample_level(
                base_level,
                s,
                t,
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            ),
            MipFilterMode::Nearest => {
                let idx = base + nearest_level(lod, last);
                let Some(level) = levels.get(idx) else {
                    return [0.0, 0.0, 0.0, 1.0];
                };
                sample_level(level, s, t, state.min_filter, state.wrap_s, state.wrap_t)
            }
            MipFilterMode::Linear => {
                let lo = base + (lod.floor() as usize).min(last);
                let hi = (lo + 1).min(max);
                let f = lod - (lo - base) as f32;
                let Some(lo_level) = levels.get(lo) else {
                    return [0.0, 0.0, 0.0, 1.0];
                };
                let a = sample_level(lo_level, s, t, state.min_filter, state.wrap_s, state.wrap_t);
                let Some(hi_level) = levels.get(hi) else {
                    return a;
                };
                let b = sample_level(hi_level, s, t, state.min_filter, state.wrap_s, state.wrap_t);
                lerp4(a, b, f)
            }
        }
    }

    /// Samples a cube map at an explicit per-lane LOD, including trilinear mip blends.
    #[inline(never)]
    pub fn sample_cube_lod(
        &self,
        state: &SamplerState,
        x: Lane4,
        y: Lane4,
        z: Lane4,
        lod: Lane4,
    ) -> [Lane4; 4] {
        if self.faces.len() < 6 || !self.has_base_texels() {
            return opaque_black();
        }
        let (face, s, t) = cube_face_quad(x, y, z);
        let faces = face.to_f32s().map(|f| f as usize);
        self.sample_cube_lod_from_lanes(state, faces, s.to_f32s(), t.to_f32s(), lod.to_f32s())
    }

    /// Per-lane cube LOD sampling from already projected face lanes. The arrays arrive by
    /// value so the helper carries no vector parameters and no prologue vector spills.
    #[inline(never)]
    fn sample_cube_lod_from_lanes(
        &self,
        state: &SamplerState,
        faces: [usize; 4],
        ss: [f32; 4],
        ts: [f32; 4],
        ls: [f32; 4],
    ) -> [Lane4; 4] {
        let mut out = [[0.0f32; 4]; 4];
        for lane in 0..4 {
            sample_cube_lod_lane(self, state, &faces, &ss, &ts, &ls, &mut out, lane);
        }
        lanes_from(out)
    }
}

/// One lane of `sample_cube_lod`, outlined so the four-lane loop keeps no results in XMMs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_lod_lane(
    tex: &Texture,
    state: &SamplerState,
    faces: &[usize; 4],
    ss: &[f32; 4],
    ts: &[f32; 4],
    ls: &[f32; 4],
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let lane = lane & 3;
    let c = tex.sample_face_lod(faces[lane], ss[lane], ts[lane], ls[lane], state);
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// Samples one image of a level at `(s, t)`, using the level's image stride.
fn sample_layer_level(
    level: &MipLevel,
    layer: usize,
    s_bits: u32,
    t_bits: u32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 || layer >= level.depth.max(1) as usize {
        return [0.0; 4];
    }
    let base = layer * level.image_texels();
    if level.is_srgb() {
        return sample_layer_level_srgb(level, base, w, h, s_bits, t_bits, filter, wrap_s, wrap_t);
    }
    let fetch = |x: usize, y: usize| read_level_bits(level, base + y * w as usize + x);
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_nearest_bits(s_bits, w, wrap_s);
            let yi = wrap_nearest_bits(t_bits, h, wrap_t);
            let (a0, a1, a2, a3) = fetch(xi, yi);
            [
                f32::from_bits(a0),
                f32::from_bits(a1),
                f32::from_bits(a2),
                f32::from_bits(a3),
            ]
        }
        FilterMode::Linear => {
            let (x0, x1, fx_bits) = wrap_coord_bits(s_bits, w, wrap_s);
            let (y0, y1, fy_bits) = wrap_coord_bits(t_bits, h, wrap_t);
            let (a0, a1, a2, a3) = fetch(x0, y0);
            let (b0, b1, b2, b3) = fetch(x1, y0);
            let (c0, c1, c2, c3) = fetch(x0, y1);
            let (d0, d1, d2, d3) = fetch(x1, y1);
            blend_layer_bits(
                a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits, fy_bits,
            )
        }
    }
}

/// sRGB-decoding sibling of [`sample_layer_level`], outlined to keep its LUT out of the
/// linear path's frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_layer_level_srgb(
    level: &MipLevel,
    base: usize,
    w: u32,
    h: u32,
    s_bits: u32,
    t_bits: u32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    let fetch = |x: usize, y: usize| read_level_srgb_bits(level, base + y * w as usize + x);
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_nearest_bits(s_bits, w, wrap_s);
            let yi = wrap_nearest_bits(t_bits, h, wrap_t);
            let (a0, a1, a2, a3) = fetch(xi, yi);
            [
                f32::from_bits(a0),
                f32::from_bits(a1),
                f32::from_bits(a2),
                f32::from_bits(a3),
            ]
        }
        FilterMode::Linear => {
            let (x0, x1, fx_bits) = wrap_coord_bits(s_bits, w, wrap_s);
            let (y0, y1, fy_bits) = wrap_coord_bits(t_bits, h, wrap_t);
            let (a0, a1, a2, a3) = fetch(x0, y0);
            let (b0, b1, b2, b3) = fetch(x1, y0);
            let (c0, c1, c2, c3) = fetch(x0, y1);
            let (d0, d1, d2, d3) = fetch(x1, y1);
            blend_layer_bits(
                a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits, fy_bits,
            )
        }
    }
}

/// Exact layer texel fetch; out-of-range reads `[0, 0, 0, 0]` per ES 3.0 §8.9.2.
fn fetch_layer_texel(level: &MipLevel, layer: usize, x: i64, y: i64) -> [f32; 4] {
    let (w, h) = (level.width as i64, level.height as i64);
    if x < 0 || y < 0 || x >= w || y >= h || layer >= level.depth.max(1) as usize {
        return [0.0; 4];
    }
    let c = read_level_texel(
        level,
        layer * level.image_texels() + y as usize * w as usize + x as usize,
    );
    if level.is_srgb() {
        srgb_rgba(c)
    } else {
        c
    }
}

/// Clamps a float layer index to a valid array layer.
fn array_layer(layer_f: f32, depth: u32) -> usize {
    if !layer_f.is_finite() {
        return 0;
    }
    let last = depth.max(1) as i64 - 1;
    (round_nonneg(layer_f) as i64).min(last) as usize
}

/// The one array layer every active lane resolves to, or `None` when they disagree.
#[inline(always)]
fn uniform_array_layer(layer: &Lane16, qm: u8, depth: u32) -> Option<usize> {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if qm == 0xF {
            let last = depth.max(1) as i64 - 1;
            let last_i = last as i32;
            let last_f = Lane4::splat_f32(last as f32);
            let zero = Lane4::zero();
            let half = Lane4::splat_f32(0.5);
            let one = i32x4_splat(1);
            let abs_mask = i32x4_splat(0x7fff_ffff);
            let inf_bits = i32x4_splat(0x7f80_0000);
            let layer_lane = |x: Lane4| -> v128 {
                let t = x.trunc();
                let frac = x.sub(t);
                let inc = v128_and(frac.ge(half).0, one);
                let tc = t.max(zero).min(last_f);
                let ti = crate::math::trunc_i32_bounded_v128(tc.0);
                let r = i32x4_min(i32x4_add(ti, inc), i32x4_splat(last_i));
                let finite = i32x4_lt(v128_and(x.0, abs_mask), inf_bits);
                lane_select_i32(r, i32x4_splat(0), finite)
            };
            let r0 = layer_lane(layer.0[0]);
            let r1 = layer_lane(layer.0[1]);
            let r2 = layer_lane(layer.0[2]);
            let r3 = layer_lane(layer.0[3]);
            let lo = i32x4_min(i32x4_min(r0, r1), i32x4_min(r2, r3));
            let hi = i32x4_max(i32x4_max(r0, r1), i32x4_max(r2, r3));
            let same = i32x4_shuffle::<0, 0, 0, 0>(lo, lo);
            let eq = v128_and(i32x4_eq(lo, hi), i32x4_eq(lo, same));
            if i8x16_bitmask(eq) == 0xffff {
                return Some(i32x4_extract_lane::<0>(lo) as usize);
            }
            return None;
        }
    }
    let mut found: Option<usize> = None;
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        for l in layer.0[q].to_f32s() {
            let idx = array_layer(l, depth);
            match found {
                Some(prev) if prev != idx => return None,
                _ => found = Some(idx),
            }
        }
    }
    found
}

/// One RGBA8 array layer's pixels, sliced out of a level's storage.
#[inline(always)]
fn array_layer_pixels(level: &MipLevel, layer: usize) -> Option<&[[u8; 4]]> {
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let image = level.image_texels();
    if image == 0 {
        return None;
    }
    let start = layer.checked_mul(image)?.checked_mul(4)?;
    let slice = bytes.get(start..start.checked_add(image * 4)?)?;
    Some(slice.as_chunks::<4>().0)
}

/// Samples one RGBA8 pixel slice (a whole level or one array layer) with the widest kernel.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_slice_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let (ws, wt) = (axis_wrap(w, state.wrap_s), axis_wrap(h, state.wrap_t));
    let pot = w.is_power_of_two() && h.is_power_of_two();
    match (FastWrap::new(ws), FastWrap::new(wt)) {
        (Some(fs), Some(ft)) if pot => match filter {
            FilterMode::Linear => sample_u8_linear_pot_4quads(pixels, w, h, fs, ft, u, v, qm, out),
            FilterMode::Nearest => {
                sample_u8_nearest_pot_4quads(pixels, w, h, fs, ft, u, v, qm, out)
            }
        },
        _ => match filter {
            FilterMode::Linear => sample_u8_linear_npot_4quads(pixels, w, h, ws, wt, u, v, qm, out),
            FilterMode::Nearest => {
                sample_u8_nearest_npot_4quads(pixels, w, h, ws, wt, u, v, qm, out)
            }
        },
    }
}

/// Writes one float into lane `lane` of a vector, for the scalar-lane sample helpers.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn replace_f32_lane(v: v128, lane: usize, x: f32) -> v128 {
    match lane {
        0 => f32x4_replace_lane::<0>(v, x),
        1 => f32x4_replace_lane::<1>(v, x),
        2 => f32x4_replace_lane::<2>(v, x),
        _ => f32x4_replace_lane::<3>(v, x),
    }
}

/// Writes one sampled lane's four channels straight into quad `q` of `out`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_lane_into(out: &mut [Lane16; 4], q: usize, lane: usize, c: [f32; 4]) {
    let q = q & 3;
    let lane = lane & 3;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        out[0].0[q] = Lane4(replace_f32_lane(out[0].0[q].0, lane, c[0]));
        out[1].0[q] = Lane4(replace_f32_lane(out[1].0[q].0, lane, c[1]));
        out[2].0[q] = Lane4(replace_f32_lane(out[2].0[q].0, lane, c[2]));
        out[3].0[q] = Lane4(replace_f32_lane(out[3].0[q].0, lane, c[3]));
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        out[0].0[q].0[lane] = c[0].to_bits();
        out[1].0[q].0[lane] = c[1].to_bits();
        out[2].0[q].0[lane] = c[2].to_bits();
        out[3].0[q].0[lane] = c[3].to_bits();
    }
}

/// Samples one 2D-array lane straight into quad `q` of `out`, so the batch keeps no
/// lane vectors live across the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_array_lane_into(
    tex: &Texture,
    state: &SamplerState,
    us: &[f32; 4],
    vs: &[f32; 4],
    ls: &[f32; 4],
    lods: Option<&[f32; 4]>,
    out: &mut [Lane16; 4],
    q: usize,
    lane: usize,
) {
    let lane = lane & 3;
    let lod = lods.map_or(0.0, |v| v[lane]);
    let c = sample_array_lane(tex, state, us[lane], vs[lane], ls[lane], lod);
    write_lane_into(out, q, lane, c);
}

/// Samples one 2D-array lane at `layer_f` and explicit `lod`.
#[inline(never)]
fn sample_array_lane(
    tex: &Texture,
    state: &SamplerState,
    u: f32,
    v: f32,
    layer_f: f32,
    lod: f32,
) -> [f32; 4] {
    let Some((window, _)) = tex.level_window(0, state) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let Some(base) = window.first() else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let layer = array_layer(layer_f, base.depth);
    let last = window.len().saturating_sub(1);
    let l = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    if l <= 0.0 {
        return sample_layer_level(
            base,
            layer,
            u.to_bits(),
            v.to_bits(),
            state.mag_filter,
            state.wrap_s,
            state.wrap_t,
        );
    }
    let l = l.min(last as f32);
    match state.mip_filter {
        MipFilterMode::None => sample_layer_level(
            base,
            layer,
            u.to_bits(),
            v.to_bits(),
            state.min_filter,
            state.wrap_s,
            state.wrap_t,
        ),
        MipFilterMode::Nearest => {
            let idx = nearest_level(l, last);
            let Some(level) = window.get(idx) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            sample_layer_level(
                level,
                layer,
                u.to_bits(),
                v.to_bits(),
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            )
        }
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(last);
            let hi = (lo + 1).min(last);
            let Some(lo_level) = window.get(lo) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            let a = sample_layer_level(
                lo_level,
                layer,
                u.to_bits(),
                v.to_bits(),
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            );
            let Some(hi_level) = window.get(hi) else {
                return a;
            };
            let b = sample_layer_level(
                hi_level,
                layer,
                u.to_bits(),
                v.to_bits(),
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            );
            lerp4(a, b, l - lo as f32)
        }
    }
}

/// Samples one RGBA8 array quad at a single level, writing `out[q]`; false for huge coords.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_array_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    base_layers: u32,
    layers: u32,
    layer_stride: usize,
    ws: TapRule,
    wt: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    layer: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let scale = Lane4::splat_f32(INV_255);
    let ls = layer.to_f32s();
    let layer_idx = [
        array_layer(ls[0], base_layers),
        array_layer(ls[1], base_layers),
        array_layer(ls[2], base_layers),
        array_layer(ls[3], base_layers),
    ];
    let fetch =
        |index: usize| Lane4::from_u8x4(pixels.get(index).copied().unwrap_or([0; 4])).mul(scale);
    match filter {
        FilterMode::Nearest => {
            let (Some(xs), Some(ys)) = (nearest_rule_4(ws, u), nearest_rule_4(wt, v)) else {
                return false;
            };
            let (xs, ys) = (tap_array(xs), tap_array(ys));
            let mut px = [Lane4::zero(); 4];
            for l in 0..4 {
                if layer_idx[l] < layers as usize {
                    px[l] = fetch(layer_idx[l] * layer_stride + ys[l] * w + xs[l]);
                }
            }
            write_quad_into(out, q, Lane4::transpose4(px));
        }
        FilterMode::Linear => {
            let Some(x) = fast_taps_rule(ws, u) else {
                return false;
            };
            let (x0, x1, fx) = (tap_array(x.0), tap_array(x.1), x.2.to_f32s());
            let Some(y) = fast_taps_rule(wt, v) else {
                return false;
            };
            let (y0, y1, fy) = (tap_array(y.0), tap_array(y.1), y.2.to_f32s());
            let mut px = [Lane4::zero(); 4];
            for l in 0..4 {
                if layer_idx[l] >= layers as usize {
                    continue;
                }
                let base = layer_idx[l] * layer_stride;
                let r0 = base + y0[l] * w;
                let r1 = base + y1[l] * w;
                px[l] = blend_rgba(
                    fetch(r0 + x0[l]),
                    fetch(r0 + x1[l]),
                    fetch(r1 + x0[l]),
                    fetch(r1 + x1[l]),
                    fx[l],
                    fy[l],
                );
            }
            write_quad_into(out, q, Lane4::transpose4(px));
        }
    }
    true
}

/// Batched 2D-array RGBA8 path: resolves the level window and storage once per batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_array_16_fast(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    layer: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = levels.len().saturating_sub(1);
    let Some((idx, filter)) = batch_lod_plan(state, max, lod, qm) else {
        return false;
    };
    let Some(level) = levels.get(idx) else {
        return false;
    };
    let Some(base) = levels.first() else {
        return false;
    };
    let (w, h, layers) = (level.width, level.height, level.depth.max(1));
    if w == 0 || h == 0 || layers == 0 || level.is_srgb() {
        return false;
    }
    let TexelData::U8(bytes) = &level.data else {
        return false;
    };
    let Some(texels) = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(layers as usize))
    else {
        return false;
    };
    let Some(len) = texels.checked_mul(4) else {
        return false;
    };
    let Some(bytes) = bytes.get(..len) else {
        return false;
    };
    let pixels = bytes.as_chunks::<4>().0;
    if pixels.len() != texels {
        return false;
    }
    let ws = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let wt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    let wu = w as usize;
    let layer_stride = wu.saturating_mul(h as usize);
    let base_layers = base.depth.max(1);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        if !sample_array_quad_into(
            pixels,
            wu,
            base_layers,
            layers,
            layer_stride,
            ws,
            wt,
            filter,
            u.0[q],
            v.0[q],
            layer.0[q],
            out,
            q,
        ) {
            return false;
        }
    }
    true
}

/// Samples one 3D level at `(s, t, r)`, with trilinear interpolation across `z`.
#[allow(clippy::too_many_arguments)]
fn sample_3d_level(
    level: &MipLevel,
    s_bits: u32,
    t_bits: u32,
    r_bits: u32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    wrap_r: WrapMode,
) -> [f32; 4] {
    let (w, h, d) = (level.width, level.height, level.depth.max(1));
    if w == 0 || h == 0 || d == 0 {
        return [0.0; 4];
    }
    let srgb = level.is_srgb();
    let fetch = |x: usize, y: usize, z: usize| {
        let idx = (z * h as usize + y) * w as usize + x;
        if srgb {
            read_level_srgb_bits(level, idx)
        } else {
            read_level_bits(level, idx)
        }
    };
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_nearest_bits(s_bits, w, wrap_s);
            let yi = wrap_nearest_bits(t_bits, h, wrap_t);
            let zi = wrap_nearest_bits(r_bits, d, wrap_r);
            let (a0, a1, a2, a3) = fetch(xi, yi, zi);
            [
                f32::from_bits(a0),
                f32::from_bits(a1),
                f32::from_bits(a2),
                f32::from_bits(a3),
            ]
        }
        FilterMode::Linear => {
            let (x0, x1, fx_bits) = wrap_coord_bits(s_bits, w, wrap_s);
            let (y0, y1, fy_bits) = wrap_coord_bits(t_bits, h, wrap_t);
            let (z0, z1, fz_bits) = wrap_coord_bits(r_bits, d, wrap_r);
            let plane = |z: usize| {
                let (a0, a1, a2, a3) = fetch(x0, y0, z);
                let (b0, b1, b2, b3) = fetch(x1, y0, z);
                let (c0, c1, c2, c3) = fetch(x0, y1, z);
                let (d0, d1, d2, d3) = fetch(x1, y1, z);
                blend_layer_lane_bits(
                    a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits,
                    fy_bits,
                )
            };
            let lo = plane(z0);
            let hi = plane(z1);
            lerp_lane4(lo, hi, f32::from_bits(fz_bits)).to_f32s()
        }
    }
}

/// Exact 3D texel fetch; out-of-range reads `[0, 0, 0, 0]`.
fn fetch_3d_texel(level: &MipLevel, x: i64, y: i64, z: i64) -> [f32; 4] {
    let (w, h, d) = (
        level.width as i64,
        level.height as i64,
        level.depth.max(1) as i64,
    );
    if x < 0 || y < 0 || z < 0 || x >= w || y >= h || z >= d {
        return [0.0; 4];
    }
    let c = read_level_texel(
        level,
        (z as usize * h as usize + y as usize) * w as usize + x as usize,
    );
    if level.is_srgb() {
        srgb_rgba(c)
    } else {
        c
    }
}

/// Samples one 3D lane straight into quad `q` of `out`, so the batch keeps no lane
/// vectors live across the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_lane_into(
    tex: &Texture,
    state: &SamplerState,
    us: &[f32; 4],
    vs: &[f32; 4],
    ws: &[f32; 4],
    lods: Option<&[f32; 4]>,
    out: &mut [Lane16; 4],
    q: usize,
    lane: usize,
) {
    let lane = lane & 3;
    let lod = lods.map_or(0.0, |v| v[lane]);
    let c = sample_3d_lane(tex, state, us[lane], vs[lane], ws[lane], lod);
    write_lane_into(out, q, lane, c);
}

/// Samples one 3D lane at explicit `lod`.
#[inline(never)]
fn sample_3d_lane(
    tex: &Texture,
    state: &SamplerState,
    u: f32,
    v: f32,
    w: f32,
    lod: f32,
) -> [f32; 4] {
    let Some((window, _)) = tex.level_window(0, state) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let Some(base) = window.first() else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let last = window.len().saturating_sub(1);
    let l = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    let (wrap_s, wrap_t, wrap_r) = (state.wrap_s, state.wrap_t, state.wrap_r);
    let (u_bits, v_bits, w_bits) = (u.to_bits(), v.to_bits(), w.to_bits());
    if l <= 0.0 {
        return sample_3d_level(
            base,
            u_bits,
            v_bits,
            w_bits,
            state.mag_filter,
            wrap_s,
            wrap_t,
            wrap_r,
        );
    }
    let l = l.min(last as f32);
    match state.mip_filter {
        MipFilterMode::None => sample_3d_level(
            base,
            u_bits,
            v_bits,
            w_bits,
            state.min_filter,
            wrap_s,
            wrap_t,
            wrap_r,
        ),
        MipFilterMode::Nearest => {
            let idx = nearest_level(l, last);
            let Some(level) = window.get(idx) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            sample_3d_level(
                level,
                u_bits,
                v_bits,
                w_bits,
                state.min_filter,
                wrap_s,
                wrap_t,
                wrap_r,
            )
        }
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(last);
            let hi = (lo + 1).min(last);
            let Some(lo_level) = window.get(lo) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            let a = sample_3d_level(
                lo_level,
                u_bits,
                v_bits,
                w_bits,
                state.min_filter,
                wrap_s,
                wrap_t,
                wrap_r,
            );
            let Some(hi_level) = window.get(hi) else {
                return a;
            };
            let b = sample_3d_level(
                hi_level,
                u_bits,
                v_bits,
                w_bits,
                state.min_filter,
                wrap_s,
                wrap_t,
                wrap_r,
            );
            lerp4(a, b, l - lo as f32)
        }
    }
}

/// Single `(level, filter)` an explicit or implicit LOD selects without a mip blend.
#[inline(always)]
fn single_lod_plan(state: &SamplerState, lod: f32, max: usize) -> Option<(usize, FilterMode)> {
    let l = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    if l <= 0.0 {
        return Some((0, state.mag_filter));
    }
    let l = l.min(max as f32);
    match state.mip_filter {
        MipFilterMode::None => Some((0, state.min_filter)),
        MipFilterMode::Nearest => Some((nearest_level(l, max), state.min_filter)),
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(max);
            let hi = (lo + 1).min(max);
            (lo == hi || l == lo as f32).then_some((lo, state.min_filter))
        }
    }
}

/// The one `(level, filter)` every active lane selects, or `None` for divergent lanes.
#[inline(never)]
fn batch_lod_plan(
    state: &SamplerState,
    max: usize,
    lod: Option<&Lane16>,
    qm: u8,
) -> Option<(usize, FilterMode)> {
    let Some(l) = lod else {
        return single_lod_plan(state, 0.0, max);
    };
    let mut plan = None;
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        for value in l.0[q].to_f32s() {
            let p = single_lod_plan(state, value, max)?;
            match plan {
                Some(prev) if prev != p => return None,
                _ => plan = Some(p),
            }
        }
    }
    plan
}

/// Loads one RGBA8 3D texel, masking POT indices and clamping NPOT ones to the slice.
#[inline(always)]
fn fetch_3d_u8<const POT: bool>(
    pixels: &[[u8; 4]],
    raw: usize,
    bound: usize,
    scale: Lane4,
) -> Lane4 {
    let idx = if POT { raw & bound } else { raw.min(bound) };
    Lane4::from_u8x4(pixels[idx]).mul(scale)
}

/// Nearest 3D texel for one lane from resolved tap vectors.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_nearest_lane<const L: usize, const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    xs: Tap4,
    ys: Tap4,
    zs: Tap4,
    bound: usize,
    scale: Lane4,
) -> Lane4 {
    let x = tap_lane::<L>(xs);
    let y = tap_lane::<L>(ys);
    let z = tap_lane::<L>(zs);
    let raw = if POT {
        ((z << plane_shift) | (y << w_shift)) + x
    } else {
        z * plane_stride + y * w + x
    };
    fetch_3d_u8::<POT>(pixels, raw, bound, scale)
}

/// Writes one nearest 3D quad from resolved tap vectors, with explicit lanes.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_nearest_blend_into<const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    xs: Tap4,
    ys: Tap4,
    zs: Tap4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if pixels.is_empty() {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    let bound = pixels.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let p0 = sample_3d_nearest_lane::<0, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    let p1 = sample_3d_nearest_lane::<1, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    let p2 = sample_3d_nearest_lane::<2, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    let p3 = sample_3d_nearest_lane::<3, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    write_quad_into(out, q, Lane4::transpose4([p0, p1, p2, p3]));
}

/// One channel of a 2D bilinear blend on a shared-corner plane, across the four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_plane_channel<const L: usize>(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
) -> Lane4 {
    let c00 = splat_lane4(c00, L);
    let c10 = splat_lane4(c10, L);
    let c01 = splat_lane4(c01, L);
    let c11 = splat_lane4(c11, L);
    let top = c00.add(c10.sub(c00).mul(fx));
    let bot = c01.add(c11.sub(c01).mul(fx));
    top.add(bot.sub(top).mul(fy))
}

/// Shared-corner 3D linear quad: all four lanes hit one texel, so each plane's four corners
/// load once and each channel blends across the four lane fractions.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_linear_uniform_impl<const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    xa0: usize,
    xa1: usize,
    ya0: usize,
    ya1: usize,
    za0: usize,
    za1: usize,
    fx: Lane4,
    fy: Lane4,
    fz: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let bound = pixels.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let index = |z: usize, y: usize, x: usize| {
        if POT {
            (z << plane_shift) | (y << w_shift) | x
        } else {
            z * plane_stride + y * w + x
        }
    };
    let fetch = |raw: usize| fetch_3d_u8::<POT>(pixels, raw, bound, scale);
    let c00 = fetch(index(za0, ya0, xa0));
    let c10 = fetch(index(za0, ya0, xa1));
    let c01 = fetch(index(za0, ya1, xa0));
    let c11 = fetch(index(za0, ya1, xa1));
    let lo0 = blend_plane_channel::<0>(c00, c10, c01, c11, fx, fy);
    let lo1 = blend_plane_channel::<1>(c00, c10, c01, c11, fx, fy);
    let lo2 = blend_plane_channel::<2>(c00, c10, c01, c11, fx, fy);
    let lo3 = blend_plane_channel::<3>(c00, c10, c01, c11, fx, fy);
    let d00 = fetch(index(za1, ya0, xa0));
    let d10 = fetch(index(za1, ya0, xa1));
    let d01 = fetch(index(za1, ya1, xa0));
    let d11 = fetch(index(za1, ya1, xa1));
    let q = q & 3;
    out[0].0[q] = lerp_lane4_splat(
        lo0,
        blend_plane_channel::<0>(d00, d10, d01, d11, fx, fy),
        fz,
    );
    out[1].0[q] = lerp_lane4_splat(
        lo1,
        blend_plane_channel::<1>(d00, d10, d01, d11, fx, fy),
        fz,
    );
    out[2].0[q] = lerp_lane4_splat(
        lo2,
        blend_plane_channel::<2>(d00, d10, d01, d11, fx, fy),
        fz,
    );
    out[3].0[q] = lerp_lane4_splat(
        lo3,
        blend_plane_channel::<3>(d00, d10, d01, d11, fx, fy),
        fz,
    );
}

/// Runtime POT dispatch around the shared-corner 3D blend; two callers keep it outlined.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_linear_uniform_into(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    pot: bool,
    xa0: usize,
    xa1: usize,
    ya0: usize,
    ya1: usize,
    za0: usize,
    za1: usize,
    fx: Lane4,
    fy: Lane4,
    fz: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if pot {
        sample_3d_linear_uniform_impl::<true>(
            pixels,
            w,
            plane_stride,
            w_shift,
            plane_shift,
            xa0,
            xa1,
            ya0,
            ya1,
            za0,
            za1,
            fx,
            fy,
            fz,
            out,
            q,
        );
    } else {
        sample_3d_linear_uniform_impl::<false>(
            pixels,
            w,
            plane_stride,
            w_shift,
            plane_shift,
            xa0,
            xa1,
            ya0,
            ya1,
            za0,
            za1,
            fx,
            fy,
            fz,
            out,
            q,
        );
    }
}

/// Writes one linear 3D quad from resolved tap vectors, with explicit lanes. Inlined so the
/// nine tap vectors never cross a wasm ABI boundary, and unpacked to scalars before the lane
/// loop so the four lanes keep no vector state live across their gathers.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_linear_blend_into<const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    x0: Tap4,
    x1: Tap4,
    fx: Lane4,
    y0: Tap4,
    y1: Tap4,
    fy: Lane4,
    z0: Tap4,
    z1: Tap4,
    fz: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if pixels.is_empty() {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if x_taps_uniform(x0, x1) && x_taps_uniform(y0, y1) && x_taps_uniform(z0, z1) {
        let (xa0, xa1) = (tap_lane::<0>(x0), tap_lane::<0>(x1));
        let (ya0, ya1) = (tap_lane::<0>(y0), tap_lane::<0>(y1));
        let (za0, za1) = (tap_lane::<0>(z0), tap_lane::<0>(z1));
        sample_3d_linear_uniform_into(
            pixels,
            w,
            plane_stride,
            w_shift,
            plane_shift,
            POT,
            xa0,
            xa1,
            ya0,
            ya1,
            za0,
            za1,
            fx,
            fy,
            fz,
            out,
            q,
        );
        return;
    }
    let bound = pixels.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let (x0, x1, fx) = (tap_array(x0), tap_array(x1), fx.to_f32s());
    let (y0, y1, fy) = (tap_array(y0), tap_array(y1), fy.to_f32s());
    let (z0, z1, fz) = (tap_array(z0), tap_array(z1), fz.to_f32s());
    let mut px = [Lane4::zero(); 4];
    for l in 0..4 {
        let (r00, r10, r01, r11) = if POT {
            let z0b = z0[l] << plane_shift;
            let z1b = z1[l] << plane_shift;
            let y0b = y0[l] << w_shift;
            let y1b = y1[l] << w_shift;
            (z0b | y0b, z0b | y1b, z1b | y0b, z1b | y1b)
        } else {
            let z0b = z0[l] * plane_stride;
            let z1b = z1[l] * plane_stride;
            let y0b = y0[l] * w;
            let y1b = y1[l] * w;
            (z0b + y0b, z0b + y1b, z1b + y0b, z1b + y1b)
        };
        let fx = Lane4::splat_f32(fx[l]);
        let fy = Lane4::splat_f32(fy[l]);
        let lo = blend_rgba_splat(
            fetch_3d_u8::<POT>(pixels, r00 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r00 + x1[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r10 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r10 + x1[l], bound, scale),
            fx,
            fy,
        );
        let hi = blend_rgba_splat(
            fetch_3d_u8::<POT>(pixels, r01 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r01 + x1[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r11 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r11 + x1[l], bound, scale),
            fx,
            fy,
        );
        px[l] = lerp_lane4_splat(lo, hi, Lane4::splat_f32(fz[l]));
    }
    write_quad_into(out, q, Lane4::transpose4(px));
}

/// Linear plain-POT 3D quad kernel, with both wrap kinds resolved by the caller.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_quad_linear_plain_into(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    w_shift: u32,
    plane_shift: u32,
    x_repeat: bool,
    x_bound: i32,
    y_repeat: bool,
    y_bound: i32,
    z_repeat: bool,
    z_bound: i32,
    u: Lane4,
    v: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (Some(x), Some(y), Some(zt)) = (
        fast_taps_plain_bound(u, x_bound, x_repeat),
        fast_taps_plain_bound(v, y_bound, y_repeat),
        fast_taps_plain_bound(z, z_bound, z_repeat),
    ) else {
        return false;
    };
    let plane_stride = w.saturating_mul(h);
    sample_3d_linear_blend_into::<true>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        x.0,
        x.1,
        x.2,
        y.0,
        y.1,
        y.2,
        zt.0,
        zt.1,
        zt.2,
        out,
        q,
    );
    true
}

/// Samples one RGBA8 3D quad at a single level, writing `out[q]`; false for huge coords.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    pot: bool,
    w_shift: u32,
    plane_shift: u32,
    rs: TapRule,
    rt: TapRule,
    rr: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if filter == FilterMode::Linear && pot {
        if let (Some((xr, xb)), Some((yr, yb)), Some((zr, zb))) =
            (plain_tap_rule(rs), plain_tap_rule(rt), plain_tap_rule(rr))
        {
            return sample_3d_quad_linear_plain_into(
                pixels,
                w,
                h,
                w_shift,
                plane_shift,
                xr,
                xb,
                yr,
                yb,
                zr,
                zb,
                u,
                v,
                z,
                out,
                q,
            );
        }
    }
    sample_3d_quad_generic_into(
        pixels,
        w,
        h,
        pot,
        w_shift,
        plane_shift,
        rs,
        rt,
        rr,
        filter,
        u,
        v,
        z,
        out,
        q,
    )
}

/// General 3D quad kernel for nearest, NPOT and mirrored wraps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_quad_generic_into(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    pot: bool,
    w_shift: u32,
    plane_shift: u32,
    rs: TapRule,
    rt: TapRule,
    rr: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let plane_stride = w.saturating_mul(h);
    match filter {
        FilterMode::Nearest => {
            let (Some(xs), Some(ys), Some(zs)) = (
                nearest_rule_4(rs, u),
                nearest_rule_4(rt, v),
                nearest_rule_4(rr, z),
            ) else {
                return false;
            };
            if pot {
                sample_3d_nearest_blend_into::<true>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    xs,
                    ys,
                    zs,
                    out,
                    q,
                );
            } else {
                sample_3d_nearest_blend_into::<false>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    xs,
                    ys,
                    zs,
                    out,
                    q,
                );
            }
        }
        FilterMode::Linear => {
            let Some(x) = fast_taps_rule(rs, u) else {
                return false;
            };
            let Some(y) = fast_taps_rule(rt, v) else {
                return false;
            };
            let Some(zt) = fast_taps_rule(rr, z) else {
                return false;
            };
            if pot {
                sample_3d_linear_blend_into::<true>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    x.0,
                    x.1,
                    x.2,
                    y.0,
                    y.1,
                    y.2,
                    zt.0,
                    zt.1,
                    zt.2,
                    out,
                    q,
                );
            } else {
                sample_3d_linear_blend_into::<false>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    x.0,
                    x.1,
                    x.2,
                    y.0,
                    y.1,
                    y.2,
                    zt.0,
                    zt.1,
                    zt.2,
                    out,
                    q,
                );
            }
        }
    }
    true
}

/// Batched 3D RGBA8 path: resolves the level window, storage and wrap rules once per batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_batch_fast(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    w: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some((window, _)) = tex.level_window(0, state) else {
        return false;
    };
    let max = window.len().saturating_sub(1);
    let Some((idx, filter)) = batch_lod_plan(state, max, lod, qm) else {
        return false;
    };
    let Some(level) = window.get(idx) else {
        return false;
    };
    let (lw, lh, ld) = (level.width, level.height, level.depth.max(1));
    if lw == 0 || lh == 0 || ld == 0 || level.is_srgb() {
        return false;
    }
    let TexelData::U8(bytes) = &level.data else {
        return false;
    };
    let Some(texels) = (lw as usize)
        .checked_mul(lh as usize)
        .and_then(|p| p.checked_mul(ld as usize))
    else {
        return false;
    };
    let Some(len) = texels.checked_mul(4) else {
        return false;
    };
    let Some(bytes) = bytes.get(..len) else {
        return false;
    };
    let pixels = bytes.as_chunks::<4>().0;
    if pixels.len() != texels {
        return false;
    }
    let rs = TapRule::from_axis(axis_wrap(lw, state.wrap_s));
    let rt = TapRule::from_axis(axis_wrap(lh, state.wrap_t));
    let rr = TapRule::from_axis(axis_wrap(ld, state.wrap_r));
    let pot = lw.is_power_of_two() && lh.is_power_of_two() && ld.is_power_of_two();
    let w_shift = lw.trailing_zeros();
    let plane_shift = lh.trailing_zeros() + w_shift;
    let (wu, hu) = (lw as usize, lh as usize);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        if !sample_3d_quad_into(
            pixels,
            wu,
            hu,
            pot,
            w_shift,
            plane_shift,
            rs,
            rt,
            rr,
            filter,
            u.0[q],
            v.0[q],
            w.0[q],
            out,
            q,
        ) {
            return false;
        }
    }
    true
}

/// Cold per-lane 3D fallback for mip blends, sRGB, float storage and huge coordinates.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_3d_batch_scalar(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    w: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let us = u.0[q].to_f32s();
        let vs = v.0[q].to_f32s();
        let ws = w.0[q].to_f32s();
        let lods = lod.map(|l| l.0[q].to_f32s());
        for lane in 0..4 {
            sample_3d_lane_into(tex, state, &us, &vs, &ws, lods.as_ref(), out, q, lane);
        }
    }
}

/// Decodes a `GL_TEXTURE_COMPARE_FUNC` and applies ES 3.0 §3.8.14 Table 3.21:
/// the comparison is `D_ref op D_t`, so `ref_z` is the left operand and the
/// stored depth the right one (`LEQUAL` is lit when `ref_z <= depth`).
fn compare_pass(func: u32, depth: f32, ref_z: f32) -> f32 {
    let pass = match func {
        0x0200 => false,
        0x0201 => ref_z < depth,
        0x0202 => ref_z == depth,
        0x0203 => ref_z <= depth,
        0x0204 => ref_z > depth,
        0x0205 => ref_z != depth,
        0x0206 => ref_z >= depth,
        _ => true,
    };
    if pass {
        1.0
    } else {
        0.0
    }
}

/// `sampler2DShadow`: one lane's comparison, with 2x2 PCF when the filter is `LINEAR`.
#[inline(never)]
fn sample_shadow_lane(
    tex: &Texture,
    state: &SamplerState,
    u_bits: u32,
    v_bits: u32,
    ref_bits: u32,
) -> f32 {
    let Some((window, dims)) = tex.level_window(0, state) else {
        return 0.0;
    };
    let Some(level) = window.first() else {
        return 0.0;
    };
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return 0.0;
    }
    let ref_bits = clamp_ref_bits(ref_bits);
    let func = if state.compare_mode == 0x884E {
        state.compare_func
    } else {
        0x0203
    };
    let depth_at = |x: usize, y: usize| read_depth_bits(level, y * w as usize + x);
    let linear = state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
    if linear {
        let (x0, x1, fx_bits) = wrap_coord_bits(u_bits, w, state.wrap_s);
        let (y0, y1, fy_bits) = wrap_coord_bits(v_bits, h, state.wrap_t);
        let c00 = compare_depth_bits(func, depth_at(x0, y0), ref_bits);
        let c10 = compare_depth_bits(func, depth_at(x1, y0), ref_bits);
        let c01 = compare_depth_bits(func, depth_at(x0, y1), ref_bits);
        let c11 = compare_depth_bits(func, depth_at(x1, y1), ref_bits);
        pcf_bits(c00, c10, c01, c11, fx_bits, fy_bits)
    } else {
        let xi = wrap_nearest_bits(u_bits, w, state.wrap_s);
        let yi = wrap_nearest_bits(v_bits, h, state.wrap_t);
        compare_depth_bits(func, depth_at(xi, yi), ref_bits) as f32
    }
}

/// Clamps a lane of reference depths the way `clamp_ref_bits` does.
#[inline(always)]
fn clamp_ref_lane(z: Lane4) -> Lane4 {
    let zero = Lane4::zero();
    let finite = z.eq(z).and(z.abs().le(Lane4::splat_f32(f32::MAX)));
    let z = Lane4::select(finite, z, zero);
    z.max(zero).min(Lane4::splat_f32(1.0))
}

/// `compare_pass` over four lanes as 1.0/0.0 values, keeping `D_ref op D_t`.
#[inline(always)]
fn shadow_compare_lane(func: u32, depth: Lane4, ref_z: Lane4) -> Lane4 {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let mask = match func {
        0x0200 => return zero,
        0x0201 => depth.gt(ref_z),
        0x0202 => depth.eq(ref_z),
        0x0203 => depth.ge(ref_z),
        0x0204 => depth.lt(ref_z),
        0x0205 => depth.ne(ref_z),
        0x0206 => depth.le(ref_z),
        _ => return one,
    };
    Lane4::select(mask, one, zero)
}

/// Stored depth source of a shadow level, matching `read_depth_bits` per texel.
trait ShadowDepthSource: Copy {
    fn at(&self, index: usize) -> f32;
    fn trimmed(&self, texels: usize) -> Option<Self>;
    fn at_masked(&self, index: usize, mask: usize) -> f32;
}

/// Compact depth storage: one `f32` per texel.
#[derive(Clone, Copy)]
struct DepthSource<'a>(&'a [f32]);
impl ShadowDepthSource for DepthSource<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).copied().unwrap_or(0.0)
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        self.0[index & mask]
    }
}

/// Expanded float storage: first channel of each RGBA texel.
#[derive(Clone, Copy)]
struct F32Source<'a>(&'a [[f32; 4]]);
impl ShadowDepthSource for F32Source<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).map_or(0.0, |px| px[0])
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        self.0[index & mask][0]
    }
}

/// Expanded RGBA8 storage: first channel normalized by 255.
#[derive(Clone, Copy)]
struct U8Source<'a>(&'a [[u8; 4]]);
impl ShadowDepthSource for U8Source<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).map_or(0.0, |px| from_u8(px[0]))
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        from_u8(self.0[index & mask][0])
    }
}

/// Half-float storage: first channel of each RGBA texel.
#[derive(Clone, Copy)]
struct F16Source<'a>(&'a [[u16; 4]]);
impl ShadowDepthSource for F16Source<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).map_or(0.0, |px| f16_to_f32(px[0]))
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        f16_to_f32(self.0[index & mask][0])
    }
}

/// Loads the four lanes of one POT shadow corner from vector taps.
#[inline(always)]
fn shadow_depth_corner_pot<S: ShadowDepthSource>(
    src: S,
    x: Tap4,
    y: Tap4,
    w_shift: u32,
    mask: usize,
) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let idx = v128_or(i32x4_shl(y, w_shift), x);
        let [a, b, c, d] = tap_array(idx);
        Lane4::from_f32s(
            src.at_masked(a, mask),
            src.at_masked(b, mask),
            src.at_masked(c, mask),
            src.at_masked(d, mask),
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let xs = tap_array(x);
        let ys = tap_array(y);
        let idx = [
            (ys[0] << w_shift) | xs[0],
            (ys[1] << w_shift) | xs[1],
            (ys[2] << w_shift) | xs[2],
            (ys[3] << w_shift) | xs[3],
        ];
        Lane4::from_f32s(
            src.at_masked(idx[0], mask),
            src.at_masked(idx[1], mask),
            src.at_masked(idx[2], mask),
            src.at_masked(idx[3], mask),
        )
    }
}

/// One linear POT shadow quad over a trimmed source; false past the tap range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_quad_pot<S: ShadowDepthSource>(
    src: S,
    texels: usize,
    w_shift: u32,
    x_repeat: bool,
    x_bound: i32,
    y_repeat: bool,
    y_bound: i32,
    func: u32,
    u: Lane4,
    v: Lane4,
    ref_z: Lane4,
    active: Lane4,
    out: &mut [Lane4; 4],
    q: usize,
) -> bool {
    if texels == 0 {
        return false;
    }
    let Some(src) = src.trimmed(texels) else {
        return false;
    };
    let mask = texels - 1;
    let Some((x, y)) = fast_taps_pot_pair_dyn(x_bound, y_bound, x_repeat, y_repeat, u, v) else {
        return false;
    };
    let refs = clamp_ref_lane(ref_z);
    let d00 = shadow_depth_corner_pot(src, x.0, y.0, w_shift, mask);
    let d10 = shadow_depth_corner_pot(src, x.1, y.0, w_shift, mask);
    let d01 = shadow_depth_corner_pot(src, x.0, y.1, w_shift, mask);
    let d11 = shadow_depth_corner_pot(src, x.1, y.1, w_shift, mask);
    let c00 = shadow_compare_lane(func, d00, refs);
    let c10 = shadow_compare_lane(func, d10, refs);
    let c01 = shadow_compare_lane(func, d01, refs);
    let c11 = shadow_compare_lane(func, d11, refs);
    let top = c00.add(c10.sub(c00).mul(x.2));
    let bot = c01.add(c11.sub(c01).mul(x.2));
    let value = top.add(bot.sub(top).mul(y.2));
    let mask_active = active.ne(Lane4::zero());
    out[q] = Lane4::select(mask_active, value, Lane4::zero());
    true
}

/// Batched linear POT shadow kernel over a trimmed source, returning `None` past the tap range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_4quads_pot<S: ShadowDepthSource>(
    src: S,
    texels: usize,
    w_shift: u32,
    x_repeat: bool,
    x_bound: i32,
    y_repeat: bool,
    y_bound: i32,
    func: u32,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    if texels == 0 {
        return None;
    }
    let mut out = [Lane4::zero(); 4];
    for q in 0..4 {
        let done = sample_shadow_quad_pot(
            src,
            texels,
            w_shift,
            x_repeat,
            x_bound,
            y_repeat,
            y_bound,
            func,
            u.0[q],
            v.0[q],
            ref_z.0[q],
            active.0[q],
            &mut out,
            q,
        );
        if !done {
            return None;
        }
    }
    Some(Lane16(out))
}

/// Chooses the POT plain kernel when available, else the generic shadow kernel.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_source<S: ShadowDepthSource>(
    src: S,
    w: usize,
    h: usize,
    pot_plain: Option<(bool, i32, bool, i32)>,
    ws: TapRule,
    wt: TapRule,
    func: u32,
    linear: bool,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    if let Some((x_repeat, x_bound, y_repeat, y_bound)) = pot_plain {
        return sample_shadow_4quads_pot(
            src,
            w * h,
            w.trailing_zeros(),
            x_repeat,
            x_bound,
            y_repeat,
            y_bound,
            func,
            u,
            v,
            ref_z,
            active,
        );
    }
    sample_shadow_4quads(src, w, ws, wt, func, linear, u, v, ref_z, active)
}

/// Batched `sampler2DShadow` kernel for one depth source, returning `None` for huge coords.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_4quads<S: ShadowDepthSource>(
    src: S,
    w: usize,
    ws: TapRule,
    wt: TapRule,
    func: u32,
    linear: bool,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    let mut out = [Lane4::zero(); 4];
    for q in 0..4 {
        let refs = clamp_ref_lane(ref_z.0[q]);
        let value = if linear {
            let Some(x) = fast_taps_rule(ws, u.0[q]) else {
                return None;
            };
            let (x0, x1, fx) = (tap_array(x.0), tap_array(x.1), x.2);
            let Some(y) = fast_taps_rule(wt, v.0[q]) else {
                return None;
            };
            let (y0, y1, fy) = (tap_array(y.0), tap_array(y.1), y.2);
            let depth = |xs: [usize; 4], ys: [usize; 4]| {
                Lane4::from_f32s(
                    src.at(ys[0] * w + xs[0]),
                    src.at(ys[1] * w + xs[1]),
                    src.at(ys[2] * w + xs[2]),
                    src.at(ys[3] * w + xs[3]),
                )
            };
            let c00 = shadow_compare_lane(func, depth(x0, y0), refs);
            let c10 = shadow_compare_lane(func, depth(x1, y0), refs);
            let c01 = shadow_compare_lane(func, depth(x0, y1), refs);
            let c11 = shadow_compare_lane(func, depth(x1, y1), refs);
            let top = c00.add(c10.sub(c00).mul(fx));
            let bot = c01.add(c11.sub(c01).mul(fx));
            top.add(bot.sub(top).mul(fy))
        } else {
            let (Some(xs), Some(ys)) = (nearest_rule_4(ws, u.0[q]), nearest_rule_4(wt, v.0[q]))
            else {
                return None;
            };
            let (xs, ys) = (tap_array(xs), tap_array(ys));
            let d = Lane4::from_f32s(
                src.at(ys[0] * w + xs[0]),
                src.at(ys[1] * w + xs[1]),
                src.at(ys[2] * w + xs[2]),
                src.at(ys[3] * w + xs[3]),
            );
            shadow_compare_lane(func, d, refs)
        };
        let mask = active.0[q].ne(Lane4::zero());
        out[q] = Lane4::select(mask, value, Lane4::zero());
    }
    Some(Lane16(out))
}

/// `D_t op D_ref` for the LESS and LEQUAL shadow compares the tight clamp kernel handles,
/// keeping only one predicted branch on the compare function instead of a full switch.
#[inline(always)]
fn shadow_compare_clamped(func: u32, depth: Lane4, refs: Lane4) -> Lane4 {
    let mask = if func == 0x0203 {
        depth.ge(refs)
    } else {
        depth.gt(refs)
    };
    Lane4::select(mask, Lane4::splat_f32(1.0), Lane4::zero())
}

/// Nearest taps for one `CLAMP_TO_EDGE` axis, matching `wrap_index`'s clamp bit for bit.
#[inline(always)]
fn clamp_nearest_taps(c: Lane4, max: i32) -> Tap4 {
    let x = c.mul(Lane4::splat_f32((max + 1) as f32));
    let zero = Lane4::splat_f32(0.0);
    // `pmax(zero, x)` maps NaN and negatives to 0; `pmin` then caps infinity at `max`.
    let clamped = Lane4::splat_f32(max as f32).min(zero.max(x));
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        crate::math::trunc_i32_bounded_v128(clamped.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = clamped.to_f32s();
        tap4_from_array(core::array::from_fn(|l| fs[l] as i32 as usize))
    }
}

/// Bilinear taps for one `CLAMP_TO_EDGE` axis, matching `wrap_coord`'s clamp bit for bit.
#[inline(always)]
fn clamp_linear_taps(c: Lane4, max: i32) -> QuadAxis {
    let x = c
        .mul(Lane4::splat_f32((max + 1) as f32))
        .sub(Lane4::splat_f32(0.5));
    let fl = x.floor();
    let fr = x.sub(fl);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let zero = Lane4::splat_f32(0.0);
        let max_f = Lane4::splat_f32(max as f32);
        let i0f = max_f.min(zero.max(fl));
        let i0 = crate::math::trunc_i32_bounded_v128(i0f.0);
        let i1_next = i32x4_min(i32x4_add(i0, i32x4_splat(1)), i32x4_splat(max));
        // Scalar `fl as i64` saturates at +2^63; its `wrapping_add(1)` wraps to 0.
        let huge = fl.ge(Lane4::splat_f32(9_223_372_036_854_775_808.0));
        let zero_i = i32x4_splat(0);
        let i1 = lane_select_i32(zero_i, i1_next, fl.lt(zero).or(huge).0);
        (i0, i1, fr)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = fl.to_f32s();
        let mut t0 = [0usize; 4];
        let mut t1 = [0usize; 4];
        for l in 0..4 {
            let i0 = fs[l] as i64;
            let i1 = i0.wrapping_add(1);
            t0[l] = i0.clamp(0, max as i64) as usize;
            t1[l] = i1.clamp(0, max as i64) as usize;
        }
        (tap4_from_array(t0), tap4_from_array(t1), fr)
    }
}

/// Tight nearest `sampler2DShadow` batch for compact depth with clamp wraps and LESS/LEQUAL.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_depth_nearest_clamp_16(
    depth: &[f32],
    w: usize,
    last: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    func: u32,
) -> Lane16 {
    let zero = Lane4::zero();
    let mut out = [Lane4::zero(); 4];
    for q in 0..4 {
        let refs = clamp_ref_lane(ref_z.0[q]);
        let xs = clamp_nearest_taps(u.0[q], w_max);
        let ys = clamp_nearest_taps(v.0[q], h_max);
        let depth = depth_gather(depth, row_offset_taps(xs, ys, w), last);
        let value = shadow_compare_clamped(func, depth, refs);
        let mask = active.0[q].ne(zero);
        out[q] = Lane4::select(mask, value, zero);
    }
    Lane16(out)
}

/// Tight linear `sampler2DShadow` batch for compact depth with clamp wraps and LESS/LEQUAL.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_depth_linear_clamp_16(
    depth: &[f32],
    w: usize,
    last: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    func: u32,
) -> Lane16 {
    let zero = Lane4::zero();
    let mut out = [Lane4::zero(); 4];
    for q in 0..4 {
        let refs = clamp_ref_lane(ref_z.0[q]);
        let x = clamp_linear_taps(u.0[q], w_max);
        let y = clamp_linear_taps(v.0[q], h_max);
        let d00 = depth_gather(depth, row_offset_taps(x.0, y.0, w), last);
        let d10 = depth_gather(depth, row_offset_taps(x.1, y.0, w), last);
        let d01 = depth_gather(depth, row_offset_taps(x.0, y.1, w), last);
        let d11 = depth_gather(depth, row_offset_taps(x.1, y.1, w), last);
        let c00 = shadow_compare_clamped(func, d00, refs);
        let c10 = shadow_compare_clamped(func, d10, refs);
        let c01 = shadow_compare_clamped(func, d01, refs);
        let c11 = shadow_compare_clamped(func, d11, refs);
        let top = c00.add(c10.sub(c00).mul(x.2));
        let bot = c01.add(c11.sub(c01).mul(x.2));
        let value = top.add(bot.sub(top).mul(y.2));
        let mask = active.0[q].ne(zero);
        out[q] = Lane4::select(mask, value, zero);
    }
    Lane16(out)
}

/// Runtime-indexed filter table so `wasm-opt -O3` keeps both tight clamp kernels outlined.
type ShadowDepthClampFn =
    fn(&[f32], usize, usize, i32, i32, &Lane16, &Lane16, &Lane16, &Lane16, u32) -> Lane16;

const SHADOW_DEPTH_CLAMP: [ShadowDepthClampFn; 2] = [
    sample_shadow_depth_nearest_clamp_16,
    sample_shadow_depth_linear_clamp_16,
];

/// Tight `sampler2DShadow` batch for compact depth levels with `CLAMP_TO_EDGE` wraps and
/// LESS/LEQUAL compares; `None` for other wraps, compare functions, or truncated storage.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_depth_clamp_16(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    if state.wrap_s != WrapMode::ClampToEdge || state.wrap_t != WrapMode::ClampToEdge {
        return None;
    }
    let (window, dims) = tex.level_window(0, state)?;
    let level = window.first()?;
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return None;
    }
    let func = if state.compare_mode == 0x884E {
        state.compare_func
    } else {
        0x0203
    };
    if func != 0x0201 && func != 0x0203 {
        return None;
    }
    let TexelData::Depth(data) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || data.len() < count {
        return None;
    }
    let depth = &data[..count];
    let linear = state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
    let idx = usize::from(linear);
    Some(SHADOW_DEPTH_CLAMP[idx](
        depth,
        w as usize,
        count - 1,
        (w - 1) as i32,
        (h - 1) as i32,
        u,
        v,
        ref_z,
        active,
        func,
    ))
}

/// Batched shadow entry: resolves the window and depth source once per 16-lane batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_shadow_16_fast(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    let (window, dims) = tex.level_window(0, state)?;
    let level = window.first()?;
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return Some(Lane16([Lane4::zero(); 4]));
    }
    let func = if state.compare_mode == 0x884E {
        state.compare_func
    } else {
        0x0203
    };
    let linear = state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
    let ws = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let wt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    let pot_plain = if linear && w.is_power_of_two() && h.is_power_of_two() {
        match (plain_tap_rule(ws), plain_tap_rule(wt)) {
            (Some((xr, xb)), Some((yr, yb))) => Some((xr, xb, yr, yb)),
            _ => None,
        }
    } else {
        None
    };
    let wu = w as usize;
    let hu = h as usize;
    match &level.data {
        TexelData::Depth(d) => sample_shadow_source(
            DepthSource(d),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        TexelData::F32(d) => sample_shadow_source(
            F32Source(d.as_chunks::<4>().0),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        TexelData::U8(d) => sample_shadow_source(
            U8Source(d.as_chunks::<4>().0),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        TexelData::F16(d) => sample_shadow_source(
            F16Source(d.as_chunks::<4>().0),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        _ => None,
    }
}

/// One lane of `sampler2DShadow`, writing `out[l]` so the caller keeps the result array
/// in memory instead of vector registers across calls.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_shadow_lane_into(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    q: usize,
    l: usize,
    out: &mut [f32; 4],
) {
    let q = q & 3;
    let l = l & 3;
    if lane_f32(active.0[q], l) == 0.0 {
        return;
    }
    out[l] = sample_shadow_lane(
        tex,
        state,
        lane_f32(u.0[q], l).to_bits(),
        lane_f32(v.0[q], l).to_bits(),
        lane_f32(ref_z.0[q], l).to_bits(),
    );
}

/// One quad of `sampler2DShadow` comparisons, outlined so the 16-lane caller keeps no
/// vector lanes live across the scalar lane samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_shadow_quad(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    q: usize,
) -> Lane4 {
    let mut c = [0.0f32; 4];
    for l in 0..4 {
        sample_2d_shadow_lane_into(tex, state, u, v, ref_z, active, q, l, &mut c);
    }
    Lane4::from_f32s(c[0], c[1], c[2], c[3])
}

/// Two quads of `sampler2DShadow` comparisons, loaded from the 16-lane inputs so the
/// caller keeps only a result pair live across the second call.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_shadow_pair(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    q0: usize,
    q1: usize,
) -> [Lane4; 2] {
    let q0 = q0 & 3;
    let q1 = q1 & 3;
    [
        sample_2d_shadow_quad(tex, state, u, v, ref_z, active, q0),
        sample_2d_shadow_quad(tex, state, u, v, ref_z, active, q1),
    ]
}

/// Shadow-kernel dispatch table: the runtime index keeps `wasm-opt -O3` from folding the
/// generic format kernels into `sample_2d_shadow_16_impl`.
type ShadowFastFn =
    fn(&Texture, &SamplerState, &Lane16, &Lane16, &Lane16, &Lane16) -> Option<Lane16>;

const SHADOW_FAST: [ShadowFastFn; 2] = [sample_shadow_depth_clamp_16, sample_2d_shadow_16_fast];

/// The four quads of `sample_2d_shadow_16`, outlined so the caller is a thin wrapper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_shadow_16_impl(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    let clamp = state.wrap_s == WrapMode::ClampToEdge && state.wrap_t == WrapMode::ClampToEdge;
    let idx = usize::from(!clamp);
    if let Some(result) = SHADOW_FAST[idx](tex, state, u, v, ref_z, active) {
        return result;
    }
    if let Some(result) = SHADOW_FAST[idx ^ 1](tex, state, u, v, ref_z, active) {
        return result;
    }
    sample_2d_shadow_16_scalar(tex, state, u, v, ref_z, active)
}

/// Cold per-lane shadow fallback for compact formats and huge coordinates.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_shadow_16_scalar(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    let lo = sample_2d_shadow_pair(tex, state, u, v, ref_z, active, 0, 1);
    let hi = sample_2d_shadow_pair(tex, state, u, v, ref_z, active, 2, 3);
    Lane16([lo[0], lo[1], hi[0], hi[1]])
}

/// Samples one lane of a mixed-filter quad into `out[channel][lane]`, so the caller keeps
/// no lane vectors live across the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_lane_into(
    level: &MipLevel,
    state: &SamplerState,
    us: &[f32; 4],
    vs: &[f32; 4],
    use_min: u8,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let lane = lane & 3;
    let filter = if use_min & (1 << lane) != 0 {
        state.min_filter
    } else {
        state.mag_filter
    };
    let c = sample_level(
        level,
        us[lane],
        vs[lane],
        filter,
        state.wrap_s,
        state.wrap_t,
    );
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// Per-lane min/mag decision for one quad, outlined so the caller keeps no rho vector
/// across the threshold call and the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn quad_use_min<const REQUIRE_FINITE: bool>(
    us: &[f32; 4],
    vs: &[f32; 4],
    width: u32,
    height: u32,
    mag_rho: f32,
) -> u8 {
    let rho = quad_rho(*us, *vs, width, height);
    let mut use_min = 0u8;
    for lane in 0..4 {
        let r = rho[lane];
        if (!REQUIRE_FINITE || r.is_finite()) && r > mag_rho {
            use_min |= 1 << lane;
        }
    }
    use_min
}

/// `sample_level_lanes_into` from the scalar lane arrays, outlined so the fast paths of
/// the mixed-filter caller keep no vector values across the threshold helper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_lanes_into_usvs(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    sample_level_lanes_into(level, u, v, filter, wrap_s, wrap_t, out, q);
}

/// Per-lane mixed-filter level-0 sampling, outlined so the equal-filter fast path keeps no
/// rho arrays or lane results in its frame.
#[inline(never)]
fn sample_level0_quad_mixed(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    // `lod <= 0` selects the mag filter, so the rho test avoids the log2. Compute the
    // exp2-backed threshold first so no vector result is live across that call.
    let mag = state.mag_rho();
    let rho = quad_rho(us, vs, width, height);
    let mut use_min = 0u8;
    for lane in 0..4 {
        if rho[lane] > mag {
            use_min |= 1 << lane;
        }
    }
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut out, lane);
    }
    lanes_from(out)
}

/// Samples level 0 for a sampler without a mip filter, so no LOD is computed.
fn sample_level0_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    if state.min_filter == state.mag_filter {
        return sample_level_quad(level, us, vs, state.min_filter, state.wrap_s, state.wrap_t);
    }
    sample_level0_quad_mixed(level, us, vs, state, width, height)
}

/// Per-lane mixed-filter single-level sampling, outlined for the same reason.
#[inline(never)]
fn sample_single_level_quad_mixed(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    // `lod <= 0` selects the mag filter, so the rho test avoids the log2. Compute the
    // exp2-backed threshold first so no vector result is live across that call.
    let mag_rho = state.mag_rho();
    let rho = quad_rho(us, vs, width, height);
    let mut use_min = 0u8;
    for lane in 0..4 {
        if rho[lane].is_finite() && rho[lane] > mag_rho {
            use_min |= 1 << lane;
        }
    }
    if use_min == 0 {
        return sample_level_quad(level, us, vs, state.mag_filter, wrap_s, wrap_t);
    }
    if use_min == 0xF {
        return sample_level_quad(level, us, vs, state.min_filter, wrap_s, wrap_t);
    }
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut out, lane);
    }
    lanes_from(out)
}

/// Samples the only reachable level for a mip-filtered sampler, matching `sample_2d_lod`.
fn sample_single_level_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    if state.min_filter == state.mag_filter {
        return sample_level_quad(level, us, vs, state.mag_filter, state.wrap_s, state.wrap_t);
    }
    sample_single_level_quad_mixed(level, us, vs, state, width, height)
}

/// Samples `levels` 4-wide at one uniform quad LOD, dispatching the mip filter once.
fn sample_levels_quad(
    levels: &[MipLevel],
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    lod: f32,
) -> [Lane4; 4] {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    // A missing level or a non-finite or non-positive LOD selects the mag filter, as in
    // `sample_face_lod`; `get` keeps every level lookup panic-free.
    let Some(first) = levels.first() else {
        return [Lane4::zero(); 4];
    };
    let lod = state.clamp_lod(lod);
    if !lod.is_finite() || lod <= 0.0 {
        return sample_level_quad(first, us, vs, state.mag_filter, wrap_s, wrap_t);
    }
    let max_level = levels.len().saturating_sub(1);
    let l = lod.min(max_level as f32);
    match state.mip_filter {
        MipFilterMode::None => sample_level_quad(first, us, vs, state.min_filter, wrap_s, wrap_t),
        MipFilterMode::Nearest => {
            let idx = (round_nonneg(l) as usize).min(max_level);
            let Some(level) = levels.get(idx) else {
                return [Lane4::zero(); 4];
            };
            sample_level_quad(level, us, vs, state.min_filter, wrap_s, wrap_t)
        }
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(max_level);
            let hi = (lo + 1).min(max_level);
            let Some(low) = levels.get(lo) else {
                return [Lane4::zero(); 4];
            };
            let a = sample_level_quad(low, us, vs, state.min_filter, wrap_s, wrap_t);
            if hi == lo {
                return a;
            }
            let Some(high) = levels.get(hi) else { return a };
            let b = sample_level_quad(high, us, vs, state.min_filter, wrap_s, wrap_t);
            let f = Lane4::splat_f32(l - lo as f32);
            core::array::from_fn(|c| a[c].add(b[c].sub(a[c]).mul(f)))
        }
    }
}

/// Samples one cube face 4-wide when every lane of the quad landed on that face.
fn sample_cube_face_quad(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: [f32; 4],
    ts: [f32; 4],
) -> [Lane4; 4] {
    let Some(level) = window.first() else {
        return [Lane4::zero(); 4];
    };
    let (w, h) = dims;
    if state.mip_filter == MipFilterMode::None {
        return sample_level0_quad(level, ss, ts, state, w, h);
    }
    if window.len() <= 1 {
        return sample_single_level_quad(level, ss, ts, state, w, h);
    }
    let u = Lane4::from_f32s(ss[0], ss[1], ss[2], ss[3]);
    let v = Lane4::from_f32s(ts[0], ts[1], ts[2], ts[3]);
    let lod = state.implicit_lod(u, v, w, h);
    sample_levels_quad(window, ss, ts, state, lod)
}

/// Resolves one cube face level to POT RGBA8 pixels when the fast linear kernel applies.
fn cube_pot_level(level: &MipLevel) -> Option<(&[[u8; 4]], u32, u32)> {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 || !w.is_power_of_two() || !h.is_power_of_two() || level.is_srgb() {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    let pixels = bytes.as_chunks::<4>().0.get(..count)?;
    Some((pixels, w, h))
}

/// Mirrored-wrap POT RGBA8 cube face level; kept out of the plain-wrap helper's frame.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_pot_mirror_level_into(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (Some(ws), Some(wt)) = (fast_wrap(w, state.wrap_s), fast_wrap(h, state.wrap_t)) else {
        return false;
    };
    let (Some(x), Some(y)) = (fast_taps_lane(ws, ss), fast_taps_lane(wt, ts)) else {
        return false;
    };
    blend_quad_masked_into(out, q, pixels, w.trailing_zeros(), x, y);
    true
}

/// Samples one POT RGBA8 cube face level straight into `out`, false when it does not fit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_pot_level_quad_into(
    level: &MipLevel,
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some((pixels, w, h)) = cube_pot_level(level) else {
        return false;
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let (x_repeat, x_bound) = match state.wrap_s {
            WrapMode::Repeat => (true, (w - 1) as i32),
            WrapMode::ClampToEdge => (false, (w - 1) as i32),
            WrapMode::MirroredRepeat => {
                return cube_pot_mirror_level_into(pixels, w, h, state, ss, ts, out, q);
            }
        };
        let (y_repeat, y_bound) = match state.wrap_t {
            WrapMode::Repeat => (true, (h - 1) as i32),
            WrapMode::ClampToEdge => (false, (h - 1) as i32),
            WrapMode::MirroredRepeat => {
                return cube_pot_mirror_level_into(pixels, w, h, state, ss, ts, out, q);
            }
        };
        let Some((x, y)) = fast_taps_pot_pair_dyn(x_bound, y_bound, x_repeat, y_repeat, ss, ts)
        else {
            return false;
        };
        let w_shift = w.trailing_zeros();
        let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
        let (p00, p10, p01, p11) = if x_taps_uniform(x.0, x.1) {
            let row0 = i32x4_shl(y.0, w_shift);
            let row1 = i32x4_shl(y.1, w_shift);
            if rows_uniform(row0, row1) {
                masked_taps_rows::<true>(pixels, pixels.len() - 1, row0, row1, x.0, x.1)
            } else {
                masked_taps(pixels, w_shift, x, y)
            }
        } else {
            masked_taps(pixels, w_shift, x, y)
        };
        let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
        let scale = Lane4::splat_f32(INV_255_65536);
        write_quad_into(out, q, core::array::from_fn(|c| px[c].mul(scale)));
        true
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let (Some(ws), Some(wt)) = (fast_wrap(w, state.wrap_s), fast_wrap(h, state.wrap_t)) else {
            return false;
        };
        sample_u8_linear_pot_quad_into(pixels, w as usize, h, ss, ts, ws, wt, out, q);
        true
    }
}

/// Blends two POT RGBA8 cube face levels straight into `out`; false when a level fails.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_face_pot_blend_into(
    low: &MipLevel,
    high: &MipLevel,
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    frac: f32,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if !cube_pot_level_quad_into(low, state, ss, ts, out, q) {
        return false;
    }
    let a = quad_color(out, q);
    if !cube_pot_level_quad_into(high, state, ss, ts, out, q) {
        return false;
    }
    write_lerp_into(out, q, a, quad_color(out, q), Lane4::splat_f32(frac));
    true
}

/// Same-face cube linear sampling on the POT RGBA8 leaf kernels for every mip filter, with
/// the per-level format and wrap checks done once per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_face_pot_linear_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (w, h) = dims;
    if w == 0 || h == 0 || !w.is_power_of_two() || !h.is_power_of_two() {
        return false;
    }
    let Some(first) = window.first() else {
        return false;
    };
    let single = state.mip_filter == MipFilterMode::None || window.len() <= 1;
    let level = if single {
        first
    } else {
        let max = window.len() - 1;
        let lod = state.implicit_lod(ss, ts, w, h);
        let (lo, hi, frac) = mip_levels(lod, state.mip_filter, max);
        let Some(low) = window.get(lo) else {
            return false;
        };
        if lo != hi {
            let Some(high) = window.get(hi) else {
                return false;
            };
            return sample_cube_face_pot_blend_into(low, high, state, ss, ts, frac, out, q);
        }
        low
    };
    cube_pot_level_quad_into(level, state, ss, ts, out, q)
}

/// Same-face 4-wide sampling that writes quad `q` into `out`; RGBA8 storage goes straight
/// to the zero-trap kernels for every mip filter instead of the cold level path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_face_quad_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if state.min_filter == FilterMode::Linear
        && state.mag_filter == FilterMode::Linear
        && sample_cube_face_pot_linear_into(window, dims, state, ss, ts, out, q)
    {
        return;
    }
    sample_cube_face_quad_fallback_into(window, dims, state, ss, ts, out, q);
}

/// Same-face fallback dispatch for non-linear filters and non-POT or mixed-format levels.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_face_quad_fallback_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let single = state.mip_filter == MipFilterMode::None || window.len() <= 1;
    if !window.iter().any(|l| l.is_srgb()) {
        if single {
            // Both filters equal is the only case one kernel can serve; `rho` picks per lane.
            if state.min_filter == state.mag_filter {
                if let Some(level) = window.first() {
                    if let Some(level) = any_fast_level(level, state) {
                        fast_level_color_into(&level, state.mag_filter, ss, ts, out, q);
                        return;
                    }
                }
            }
        } else if sample_cube_mip_u8_into(window, dims, state, ss, ts, out, q) {
            return;
        }
    }
    sample_cube_face_quad_slow_into(window, dims, state, ss, ts, out, q);
}

/// One cube quad's mipmapped RGBA8 sample; false when a level needs the general path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_mip_u8_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (w, h) = dims;
    let max = window.len().saturating_sub(1);
    let lod = state.implicit_lod(ss, ts, w, h);
    let (lo, hi, frac) = mip_levels(lod, state.mip_filter, max);
    let filter = if !lod.is_finite() || lod <= 0.0 {
        state.mag_filter
    } else {
        state.min_filter
    };
    let (Some(low), Some(high)) = (window.get(lo), window.get(hi)) else {
        return false;
    };
    let Some(low) = any_fast_level(low, state) else {
        return false;
    };
    if lo == hi {
        fast_level_color_into(&low, filter, ss, ts, out, q);
        return true;
    }
    let Some(high) = any_fast_level(high, state) else {
        return false;
    };
    blend_quad_two_levels_lane(&low, &high, filter, ss, ts, Lane4::splat_f32(frac), out, q);
    true
}

/// One same-face cube quad at a per-lane explicit LOD on the RGBA8 kernels; false when a
/// level is not RGBA8 or the four lanes disagree on the level pair. The `s`/`t`/`lod`
/// lanes arrive by reference so the caller carries no projection vectors across the call.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_face_lod_into(
    window: &[MipLevel],
    state: &SamplerState,
    s: &Lane4,
    t: &Lane4,
    lod: &Lane16,
    q: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let max = window.len().saturating_sub(1);
    let lod = lod.0[q & 3];
    // `sample_face_lod` maps a non-finite LOD to 0 and clamps to `>= 0` before selecting.
    let ls = lod.to_f32s().map(|l| {
        if l.is_finite() {
            state.clamp_lod(l).max(0.0)
        } else {
            0.0
        }
    });
    let mag: [bool; 4] = ls.map(|l| l <= 0.0);
    if mag.iter().any(|m| *m) && !mag.iter().all(|m| *m) {
        // A quad that straddles `lod == 0` mixes both filters per lane.
        return false;
    }
    let clamped = ls.map(|l| l.min(max as f32));
    let (lo, hi, frac) = match state.mip_filter {
        // `lod <= 0` (or a non-finite one) selects the mag filter at level 0, unblended.
        _ if mag[0] => (0, 0, Lane4::zero()),
        MipFilterMode::None => (0, 0, Lane4::zero()),
        MipFilterMode::Nearest => {
            let idx = clamped.map(|l| nearest_level(l, max));
            if idx[0] != idx[1] || idx[0] != idx[2] || idx[0] != idx[3] {
                return false;
            }
            (idx[0], idx[0], Lane4::zero())
        }
        MipFilterMode::Linear => {
            let lo = clamped.map(|l| (l.floor() as usize).min(max));
            if lo[0] != lo[1] || lo[0] != lo[2] || lo[0] != lo[3] {
                return false;
            }
            let lo_f = lo[0] as f32;
            let frac = Lane4::from_f32s(
                clamped[0] - lo_f,
                clamped[1] - lo_f,
                clamped[2] - lo_f,
                clamped[3] - lo_f,
            );
            (lo[0], (lo[0] + 1).min(max), frac)
        }
    };
    let filter = if mag[0] {
        state.mag_filter
    } else {
        state.min_filter
    };
    let Some(low_level) = window.get(lo) else {
        return false;
    };
    if let Some(low) = any_fast_u8_level(low_level, state) {
        // U8 values are finite, so a zero fraction returns the low level exactly.
        if hi == lo || frac.eq(Lane4::zero()).mask_all() {
            return cube_u8_levels_into(&low, None, filter, s, t, &frac, out, q);
        }
        let Some(high) = window.get(hi).and_then(|l| any_fast_u8_level(l, state)) else {
            return false;
        };
        return cube_u8_levels_into(&low, Some(&high), filter, s, t, &frac, out, q);
    }
    if hi == lo {
        return cube_f16_levels_into(low_level, None, state, filter, s, t, &frac, out, q);
    }
    let Some(high_level) = window.get(hi) else {
        return false;
    };
    cube_f16_levels_into(
        low_level,
        Some(high_level),
        state,
        filter,
        s,
        t,
        &frac,
        out,
        q,
    )
}

/// Samples one U8 cube level, or blends its low/high pair, into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_u8_levels_into(
    low: &FastLevel<'_>,
    high: Option<&FastLevel<'_>>,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    frac: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    fast_level_color_into(low, filter, *s, *t, out, q);
    let Some(high) = high else {
        return true;
    };
    let a = quad_color(out, q);
    fast_level_color_into(high, filter, *s, *t, out, q);
    write_lerp_into(out, q, a, quad_color(out, q), *frac);
    true
}

/// Samples one Rgba16F cube level, or blends its low/high pair, into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_f16_levels_into(
    low_level: &MipLevel,
    high_level: Option<&MipLevel>,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    frac: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if !cube_f16_level_quad_into(low_level, state, filter, s, t, out, q) {
        return false;
    }
    let Some(high_level) = high_level else {
        return true;
    };
    let a = quad_color(out, q);
    if !cube_f16_level_quad_into(high_level, state, filter, s, t, out, q) {
        return false;
    }
    write_lerp_into(out, q, a, quad_color(out, q), *frac);
    true
}

/// One Rgba16F cube face level quad on the F16 quad kernel; false for other storage.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_f16_level_quad_into(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    ss: &Lane4,
    ts: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some(level) = f16_level(level, state) else {
        return false;
    };
    let w = level.w as usize;
    let count = w.saturating_mul(level.h as usize);
    if count == 0 {
        return false;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if filter == FilterMode::Linear {
        if let (Some((xr, xb)), Some((yr, yb))) =
            (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
        {
            if let Some((x, y)) = fast_taps_pot_pair_dyn(xb, yb, xr, yr, *ss, *ts) {
                let wv = i32x4_splat(w as i32);
                let p00 = i32x4_add(i32x4_mul(y.0, wv), x.0);
                let p10 = i32x4_add(i32x4_mul(y.0, wv), x.1);
                let p01 = i32x4_add(i32x4_mul(y.1, wv), x.0);
                let p11 = i32x4_add(i32x4_mul(y.1, wv), x.1);
                if sample_f16_linear_plain_quad(
                    level.pixels,
                    p00,
                    p10,
                    p01,
                    p11,
                    x.2,
                    y.2,
                    count - 1,
                    out,
                    q,
                ) {
                    return true;
                }
            }
        }
    }
    let shift = level.w.trailing_zeros();
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    sample_f16_level_quad_into(
        level.pixels,
        count,
        w,
        level.pot,
        shift,
        rs,
        rt,
        filter,
        *ss,
        *ts,
        out,
        q,
    )
}

/// Cold same-face fallback after the fast path declined; reprojects from the batch lanes
/// so the caller keeps no vector values live across the fast-path call.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_lod_fallback_into(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    lod: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    let xs = x.0[q].to_f32s();
    let ys = y.0[q].to_f32s();
    let zs = z.0[q].to_f32s();
    let mut faces = [0usize; 4];
    let mut ss = [0.0f32; 4];
    let mut ts = [0.0f32; 4];
    for lane in 0..4 {
        let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
        faces[lane] = face;
        ss[lane] = s;
        ts[lane] = t;
    }
    let ls = lod.0[q].to_f32s();
    let color = tex.sample_cube_lod_from_lanes(state, faces, ss, ts, ls);
    write_quad_into(out, q, color);
}

/// Cross-face explicit-LOD cube quad: samples each distinct face through the same-face
/// kernel and keeps each lane's face result.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_cross_lod_into(
    tex: &Texture,
    state: &SamplerState,
    face: Lane4,
    s: &Lane4,
    t: &Lane4,
    lod: &Lane16,
    q: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let mut acc0 = Lane4::zero();
    let mut acc1 = Lane4::zero();
    let mut acc2 = Lane4::zero();
    let mut acc3 = Lane4::zero();
    for f in 0..6usize {
        let mask = face.eq(Lane4::splat_f32(f as f32));
        if !mask.mask_any() {
            continue;
        }
        let Some((window, _)) = tex.level_window(f, state) else {
            return false;
        };
        if !sample_cube_face_lod_into(window, state, s, t, lod, q, out) {
            return false;
        }
        let sampled = quad_color(out, q);
        acc0 = Lane4::select(mask, sampled[0], acc0);
        acc1 = Lane4::select(mask, sampled[1], acc1);
        acc2 = Lane4::select(mask, sampled[2], acc2);
        acc3 = Lane4::select(mask, sampled[3], acc3);
    }
    write_quad_into(out, q, [acc0, acc1, acc2, acc3]);
    true
}

/// Cold same-face fallback for non-POT storage or mixed filters.
#[cold]
#[inline(never)]
fn sample_cube_face_quad_slow_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let color = sample_cube_face_quad(window, dims, state, ss.to_f32s(), ts.to_f32s());
    write_quad_into(out, q, color);
}

/// Base-level filter plan for a cross-face cube quad, outlined so the vector rho and
/// `exp2` stay out of the lane loop's frame.
#[inline(never)]
fn sample_cube_cross_filters(
    state: &SamplerState,
    ss: &[f32; 4],
    ts: &[f32; 4],
    w: u32,
    h: u32,
) -> [FilterMode; 4] {
    let mag = state.mag_rho();
    quad_rho(*ss, *ts, w, h).map(|r| {
        if r > mag {
            state.min_filter
        } else {
            state.mag_filter
        }
    })
}

/// Per-lane clamped LODs for a cross-face cube quad, outlined for the same reason.
#[inline(never)]
fn sample_cube_cross_lods(
    state: &SamplerState,
    ss: &[f32; 4],
    ts: &[f32; 4],
    w: u32,
    h: u32,
    add_bias: bool,
) -> [f32; 4] {
    let s_lane = Lane4::from_f32s(ss[0], ss[1], ss[2], ss[3]);
    let t_lane = Lane4::from_f32s(ts[0], ts[1], ts[2], ts[3]);
    quad_lod(s_lane, t_lane, w, h).to_f32s().map(|l| {
        if add_bias {
            state.clamp_lod(l + state.lod_bias)
        } else {
            state.clamp_lod(l)
        }
    })
}

/// Cross-face cube base-level quad, writing each lane through the outlined lane helper.
#[inline(never)]
fn sample_cube_cross_base_quad(
    tex: &Texture,
    state: &SamplerState,
    faces: &[usize; 4],
    ss: &[f32; 4],
    ts: &[f32; 4],
) -> [Lane4; 4] {
    let filters = if state.min_filter == state.mag_filter {
        [state.mag_filter; 4]
    } else {
        let (w, h) = tex.sampled_base_dims(0, state);
        sample_cube_cross_filters(state, ss, ts, w, h)
    };
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        let lane = lane & 3;
        sample_cube_cross_base_lane(
            tex,
            state,
            faces[lane],
            ss[lane],
            ts[lane],
            filters[lane],
            &mut out,
            lane,
        );
    }
    lanes_from(out)
}

/// Cross-face cube explicit-LOD quad, writing each lane through the outlined lane helper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_cross_lod_quad(
    tex: &Texture,
    state: &SamplerState,
    faces: &[usize; 4],
    ss: &[f32; 4],
    ts: &[f32; 4],
    w: u32,
    h: u32,
    add_bias: bool,
) -> [Lane4; 4] {
    let ls = sample_cube_cross_lods(state, ss, ts, w, h, add_bias);
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        let lane = lane & 3;
        sample_cube_cross_lod_lane(
            tex,
            state,
            faces[lane],
            ss[lane],
            ts[lane],
            ls[lane],
            &mut out,
            lane,
        );
    }
    lanes_from(out)
}

/// One lane of the cross-face cube base-level fallback, outlined so the four-lane loop
/// keeps no texel results in XMM registers.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_cross_base_lane(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: f32,
    t: f32,
    filter: FilterMode,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let c = match tex
        .level_window(face, state)
        .and_then(|(window, _)| window.first())
    {
        Some(level) => sample_level(level, s, t, filter, state.wrap_s, state.wrap_t),
        None => [0.0, 0.0, 0.0, 1.0],
    };
    let lane = lane & 3;
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// One lane of the cross-face cube explicit-LOD fallback, outlined for the same reason.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_cross_lod_lane(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: f32,
    t: f32,
    lod: f32,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let c = tex.sample_face_lod(face, s, t, lod, state);
    let lane = lane & 3;
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// Per-lane `sample_face_lod` body, outlined so `sample_lanes_lod` stays a thin wrapper.
#[inline(never)]
fn sample_lanes_lod_impl(
    tex: &Texture,
    us: [f32; 4],
    vs: [f32; 4],
    lod: [f32; 4],
    state: &SamplerState,
) -> [Lane4; 4] {
    let ls = lod.map(|l| state.clamp_lod(l));
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_lanes_lod_lane(tex, state, 0, us[lane], vs[lane], ls[lane], &mut out, lane);
    }
    lanes_from(out)
}

/// One lane of `sample_lanes_lod`, outlined so the four-lane loop keeps no results in XMMs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_lanes_lod_lane(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: f32,
    t: f32,
    lod: f32,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let c = tex.sample_face_lod(face, s, t, lod, state);
    let lane = lane & 3;
    for (dst, src) in out.iter_mut().zip(c) {
        dst[lane] = src;
    }
}

/// Cross-face and non-POT cube quads, outlined so the 16-wide loop keeps no lane arrays.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_cross_face_into(
    tex: &Texture,
    state: &SamplerState,
    x: Lane4,
    y: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let xs = x.to_f32s();
    let ys = y.to_f32s();
    let zs = z.to_f32s();
    let mut faces = [0usize; 4];
    let mut ss = [0.0f32; 4];
    let mut ts = [0.0f32; 4];
    for lane in 0..4 {
        let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
        faces[lane] = face;
        ss[lane] = s;
        ts[lane] = t;
    }
    // Without a mip filter the base level is the only one, and `rho <= 1` selects the
    // mag filter, so neither derivatives nor `log2` are needed.
    let color = if state.mip_filter == MipFilterMode::None {
        sample_cube_cross_base_quad(tex, state, &faces, &ss, &ts)
    } else {
        let (w, h) = tex.sampled_base_dims(0, state);
        sample_cube_cross_lod_quad(tex, state, &faces, &ss, &ts, w, h, false)
    };
    write_quad_into(out, q, color);
}

/// Samples one level for all four lanes, dispatching once on the texel storage type.
#[inline(never)]
fn sample_level_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    if level.width == 0 || level.height == 0 {
        return [Lane4::zero(); 4];
    }
    // sRGB decoding happens per texel in `fetch_texel`, so it cannot use the U8 kernels.
    if level.is_srgb() {
        return sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t);
    }
    if let TexelData::U8(bytes) = &level.data {
        return sample_level_u8_quad(
            bytes,
            level.width,
            level.height,
            us,
            vs,
            filter,
            wrap_s,
            wrap_t,
        );
    }
    // Packed levels keep the batch's TMU kernels per quad, so a batch and its reference
    // agree bit for bit; only sRGB and f32 storage keep the per-texel decode.
    if let Some(packed) = packed_level(level, wrap_s, wrap_t) {
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        return packed.color(filter, u, v);
    }
    sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t)
}

/// Lane-taking sibling of [`sample_level_quad`], so callers without a `[f32; 4]` pair
/// keep no stack arrays.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_lanes(
    level: &MipLevel,
    u: Lane4,
    v: Lane4,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    let us = u.to_f32s();
    let vs = v.to_f32s();
    if level.width == 0 || level.height == 0 {
        return [Lane4::zero(); 4];
    }
    if level.is_srgb() {
        return sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t);
    }
    if let TexelData::U8(bytes) = &level.data {
        return sample_level_u8_quad(
            bytes,
            level.width,
            level.height,
            us,
            vs,
            filter,
            wrap_s,
            wrap_t,
        );
    }
    if let Some(color) = packed_level_color_usvs(level, &us, &vs, filter, wrap_s, wrap_t) {
        return color;
    }
    sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t)
}

/// `sample_level_lanes` writing quad `q` straight into `out`, so callers keep no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_lanes_into(
    level: &MipLevel,
    u: Lane4,
    v: Lane4,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let us = u.to_f32s();
    let vs = v.to_f32s();
    if level.width == 0 || level.height == 0 {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    if level.is_srgb() {
        sample_level_float_quad_into(level, &us, &vs, filter, wrap_s, wrap_t, out, q);
        return;
    }
    if let TexelData::U8(bytes) = &level.data {
        sample_level_u8_quad_into(
            bytes,
            level.width,
            level.height,
            &us,
            &vs,
            filter,
            wrap_s,
            wrap_t,
            out,
            q,
        );
        return;
    }
    if packed_level_color_into_usvs(level, &us, &vs, filter, wrap_s, wrap_t, out, q) {
        return;
    }
    sample_level_float_quad_into(level, &us, &vs, filter, wrap_s, wrap_t, out, q);
}

/// Two-level blend of [`sample_level_lanes`] for an explicit-LOD quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_lanes_blend(
    low: &MipLevel,
    high: &MipLevel,
    u: Lane4,
    v: Lane4,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    f: Lane4,
) -> [Lane4; 4] {
    let a = sample_level_lanes(low, u, v, filter, wrap_s, wrap_t);
    let b = sample_level_lanes(high, u, v, filter, wrap_s, wrap_t);
    [
        a[0].add(b[0].sub(a[0]).mul(f)),
        a[1].add(b[1].sub(a[1]).mul(f)),
        a[2].add(b[2].sub(a[2]).mul(f)),
        a[3].add(b[3].sub(a[3]).mul(f)),
    ]
}

/// One lane of [`sample_level_float_quad`], writing its channels into `out[channel][lane]`
/// so the caller keeps no lane vectors live across the scalar sample.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_float_lane_scalar_into(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let lane = lane & 3;
    let c = sample_level(level, us[lane], vs[lane], filter, wrap_s, wrap_t);
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// One lane of [`sample_level_float_quad_into`], writing straight into quad `q` of `out`
/// so the caller keeps no lane vectors live across the scalar sample.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_float_lane_into(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
    lane: usize,
) {
    let lane = lane & 3;
    let c = sample_level(level, us[lane], vs[lane], filter, wrap_s, wrap_t);
    write_lane_into(out, q, lane, c);
}

/// Float-storage sibling of the U8 quad path, out of line so the mip dispatcher does not
/// repeat its four scalar lanes at every call site.
#[inline(never)]
fn sample_level_float_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_float_lane_scalar_into(
            level, &us, &vs, filter, wrap_s, wrap_t, &mut out, lane,
        );
    }
    lanes_from(out)
}

/// `sample_level_float_quad` writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_float_quad_into(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    for lane in 0..4 {
        sample_level_float_lane_into(level, us, vs, filter, wrap_s, wrap_t, out, q, lane);
    }
}

/// Up to `MAX_SAMPLERS` bound textures and their sampler state.
#[derive(Debug)]
pub struct BoundSamplers<'a> {
    pub units: [Option<(&'a Texture, SamplerState)>; MAX_SAMPLERS],
}

/// Implicit-LOD offset for a 4x4 super-quad: its four lane centres are 2 pixels apart, so
/// the sampled `rho` is twice the per-pixel value and `log2(rho)` is one level too high.
pub const SUPER_QUAD_LOD_BIAS: f32 = -1.0;

/// `2^x` for the whole biases `set_coarse_lod` uses, with the libm call kept out of line
/// so hot mixed-filter paths carry no vector values across a call.
#[inline(always)]
fn exp2_bias_exact(x: f32) -> f32 {
    if x == 0.0 {
        1.0
    } else if x == 1.0 {
        2.0
    } else if x == 2.0 {
        4.0
    } else {
        exp2_libm(x)
    }
}

/// Out-of-line `2^x` for non-whole bias values.
#[cold]
#[inline(never)]
fn exp2_libm(x: f32) -> f32 {
    x.exp2()
}

/// Copies `state` with `bias` added to its implicit-LOD offset; `0.0` returns it unchanged.
#[inline(always)]
fn with_lod_bias(state: &SamplerState, bias: f32) -> SamplerState {
    let mut state = *state;
    if bias != 0.0 {
        state.lod_bias += bias;
    }
    state
}

/// The 16-wide implicit-LOD 2D sampler body, on a borrowed sampler state.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_bound(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let Some((levels, dims)) = tex.level_window(0, state) else {
        fill_missing(active, out);
        return;
    };
    let (w, h) = dims;
    if w == 0 || h == 0 {
        fill_missing(active, out);
        return;
    }
    let Some(level) = levels.first() else {
        fill_missing(active, out);
        return;
    };
    // Compute the 4-bit quad mask once; every path below writes each active quad whole.
    let qm = if active.mask_all() {
        0xF
    } else {
        let qm = active_mask(active);
        if qm == 0 {
            return;
        }
        clear_inactive_mask(qm, out);
        qm
    };
    // Without a mip filter, or with one level, only the base level is reachable.
    let single = state.mip_filter == MipFilterMode::None || levels.len() <= 1;
    // One level and matching filters take the widest kernel; any mip-filtered batch on a
    // level with a kernel goes to the batched mip sampler, which picks the level per quad.
    if single && state.min_filter == state.mag_filter {
        let filter = state.min_filter;
        if !level.is_srgb() {
            if let Some(pot) = pot_u8_linear(level, state) {
                match filter {
                    FilterMode::Linear => sample_u8_linear_pot_4quads(
                        pot.pixels, pot.w, pot.h, pot.ws, pot.wt, u, v, qm, out,
                    ),
                    FilterMode::Nearest => sample_u8_nearest_pot_4quads(
                        pot.pixels, pot.w, pot.h, pot.ws, pot.wt, u, v, qm, out,
                    ),
                }
                return;
            }
            if let Some(npot) = npot_u8_linear(level, state) {
                match filter {
                    FilterMode::Linear => sample_u8_linear_npot_4quads(
                        npot.pixels,
                        npot.w,
                        npot.h,
                        npot.ws,
                        npot.wt,
                        u,
                        v,
                        qm,
                        out,
                    ),
                    FilterMode::Nearest => sample_u8_nearest_npot_4quads(
                        npot.pixels,
                        npot.w,
                        npot.h,
                        npot.ws,
                        npot.wt,
                        u,
                        v,
                        qm,
                        out,
                    ),
                }
                return;
            }
            if let Some(packed) = packed_level(level, state.wrap_s, state.wrap_t) {
                packed.quads(filter, u, v, qm, out);
                return;
            }
        } else if sample_srgb_u8_level_4quads(level, state, filter, u, v, qm, out) {
            return;
        }
        // HDR colour and depth shadow maps are F32/F16 storage: one reachable level takes
        // the same integer taps and SIMD bilerp instead of four scalar `sample_level` calls.
        if sample_f32_level_4quads(level, state, filter, u, v, qm, out)
            || sample_depth_level_4quads(level, state, filter, u, v, qm, out)
            || sample_f16_level_4quads(level, state, filter, u, v, qm, out)
        {
            return;
        }
        sample_2d_16_slow(state, levels, u, v, active, out);
        return;
    }
    if !single && level.is_srgb() && sample_2d_mip_srgb_16(levels, state, (w, h), u, v, qm, out) {
        return;
    }
    let fast = if single {
        None
    } else {
        any_fast_level(level, state)
    };
    if let Some(fast) = fast {
        match fast.kind() {
            GatherKind::Pot => sample_2d_mip_pot_16(levels, state, (w, h), u, v, qm, active, out),
            GatherKind::Npot => sample_2d_mip_npot_16(levels, state, (w, h), u, v, qm, active, out),
        }
        return;
    }
    sample_2d_16_slow(state, levels, u, v, active, out);
}

/// Coarse-LOD biased variant of [`sample_2d_16_bound`], outlined so the hot path keeps
/// no biased `SamplerState` in its frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_biased(
    tex: &Texture,
    state: &SamplerState,
    bias: f32,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let biased = with_lod_bias(state, bias);
    sample_2d_16_bound(tex, &biased, u, v, active, out);
}

/// The 16-wide cube sampler body, on a borrowed sampler state.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_16_bound(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let qm = active_mask_clear(active, out);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        tex.sample_cube_quad_into(state, x.0[q], y.0[q], z.0[q], out, q);
    }
}

/// Coarse-LOD biased variant of [`sample_cube_16_bound`].
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_16_biased(
    tex: &Texture,
    state: &SamplerState,
    bias: f32,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let biased = with_lod_bias(state, bias);
    sample_cube_16_bound(tex, &biased, x, y, z, active, out);
}

impl<'a> BoundSamplers<'a> {
    pub fn new() -> Self {
        Self {
            units: [None; MAX_SAMPLERS],
        }
    }

    /// Sets the implicit-LOD offset on every bound unit. `true` selects the 4x4 super-quad
    /// bias; `false` restores the per-pixel 2x2 behaviour, the default for every draw.
    pub fn set_coarse_lod(&mut self, enabled: bool) {
        let bias = if enabled { SUPER_QUAD_LOD_BIAS } else { 0.0 };
        for (_, state) in self.units.iter_mut().flatten() {
            state.lod_bias = bias;
        }
    }

    /// True when a bound sampler samples mipmaps or uses different min/mag filters, so its
    /// implicit LOD reads lane derivatives. A `false` draw needs no 4x4 helper lanes.
    pub fn any_mip_or_dual_filter(&self) -> bool {
        self.units.iter().flatten().any(|(_, state)| {
            state.mip_filter != MipFilterMode::None || state.min_filter != state.mag_filter
        })
    }

    /// The 16-wide implicit-LOD 2D sampler with an extra LOD `bias` on every bound unit.
    #[allow(clippy::too_many_arguments)]
    fn sample_2d_16_at(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        let Some((tex, state)) = self.get(sampler) else {
            fill_missing(active, out);
            return;
        };
        if bias == 0.0 {
            sample_2d_16_bound(tex, state, u, v, active, out);
        } else {
            sample_2d_16_biased(tex, state, bias, u, v, active, out);
        }
    }

    /// The 16-wide implicit-LOD cube sampler with an extra LOD `bias` on every bound unit.
    #[allow(clippy::too_many_arguments)]
    fn sample_cube_16_at(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        let Some((tex, state)) = self.get(sampler) else {
            fill_missing(active, out);
            return;
        };
        if tex.faces.len() < 6 || !tex.has_base_texels() {
            fill_missing(active, out);
            return;
        }
        if bias == 0.0 {
            sample_cube_16_bound(tex, state, x, y, z, active, out);
        } else {
            sample_cube_16_biased(tex, state, bias, x, y, z, active, out);
        }
    }

    /// Binds `tex` to `unit`; returns false when `unit` is out of range.
    pub fn bind(&mut self, unit: u8, tex: &'a Texture, state: SamplerState) -> bool {
        match self.units.get_mut(unit as usize) {
            Some(slot) => {
                *slot = Some((tex, state));
                true
            }
            None => false,
        }
    }

    fn get(&self, unit: u8) -> Option<(&'a Texture, &SamplerState)> {
        self.units
            .get(unit as usize)
            .and_then(|slot| slot.as_ref())
            .map(|(tex, state)| (*tex, state))
    }

    /// Slot lookup for the wide entry points, which address units as `usize`.
    fn get_slot(&self, unit: usize) -> Option<(&'a Texture, &SamplerState)> {
        self.units
            .get(unit)
            .and_then(|slot| slot.as_ref())
            .map(|(tex, state)| (*tex, state))
    }

    /// Cube sampling at an explicit per-lane LOD, including trilinear mip blends.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            fill_missing(active, out);
            return;
        };
        if tex.faces.len() < 6 || !tex.has_base_texels() {
            fill_missing(active, out);
            return;
        }
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            tex.sample_cube_lod_quad_into(state, x, y, z, lod, out, q);
        }
    }

    /// `sampler2DShadow`: compares each lane's reference against the stored depth.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_2d_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        let Some((tex, state)) = self.get_slot(slot) else {
            return Lane16([Lane4::zero(); 4]);
        };
        sample_2d_shadow_16_impl(tex, state, u, v, ref_z, active)
    }

    /// `sampler2DArray` sampling with a per-lane layer index.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_2d_array_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_array_batch(slot, u, v, layer, None, active, out);
    }

    /// `sampler2DArray` sampling at an explicit per-lane LOD.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_2d_array_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_array_batch(slot, u, v, layer, Some(lod), active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_array_batch(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: Option<&Lane16>,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            fill_missing(active, out);
            return;
        };
        if qm == 0 {
            return;
        }
        // One layer for the whole batch is the common CSM/terrain/atlas draw: slice that
        // layer and run the 16-wide kernels on it instead of four scalar lane samples.
        if let Some((levels, _)) = tex.level_window(0, state) {
            if let Some(first) = levels.first() {
                if let Some(layer_i) = uniform_array_layer(layer, qm, first.depth.max(1)) {
                    let max = levels.len().saturating_sub(1);
                    // `sample_array_lane` reads level 0 at `lod <= 0` and one level otherwise.
                    let level = if lod.is_none() || lod.is_some_and(|l| lod_le_zero(l, qm)) {
                        (state.min_lod <= 0.0).then_some((0, state.mag_filter))
                    } else if state.mip_filter != MipFilterMode::None {
                        lod.and_then(|l| uniform_integer_lod(l, qm, state, max))
                            .map(|i| (i, state.min_filter))
                    } else {
                        None
                    };
                    if let Some((idx, filter)) = level {
                        if let Some(level) = levels.get(idx) {
                            if !level.is_srgb() {
                                if let Some(pixels) = array_layer_pixels(level, layer_i) {
                                    let (w, h) = (level.width, level.height);
                                    sample_u8_slice_4quads(
                                        pixels, w, h, state, filter, u, v, qm, out,
                                    );
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            if sample_array_16_fast(levels, state, u, v, layer, lod, qm, out) {
                return;
            }
        }
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let us = u.0[q].to_f32s();
            let vs = v.0[q].to_f32s();
            let ls = layer.0[q].to_f32s();
            let lods = lod.map(|l| l.0[q].to_f32s());
            for lane in 0..4 {
                sample_array_lane_into(tex, state, &us, &vs, &ls, lods.as_ref(), out, q, lane);
            }
        }
    }

    /// `sampler3D` sampling with trilinear interpolation across `z`.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_3d_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_3d_batch(slot, u, v, w, None, active, out);
    }

    /// `sampler3D` sampling at an explicit per-lane LOD.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_3d_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_3d_batch(slot, u, v, w, Some(lod), active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_3d_batch(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: Option<&Lane16>,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            fill_missing(active, out);
            return;
        };
        if qm == 0 {
            return;
        }
        if sample_3d_batch_fast(tex, state, u, v, w, lod, qm, out) {
            return;
        }
        sample_3d_batch_scalar(tex, state, u, v, w, lod, qm, out);
    }

    /// Exact `texelFetch` for a 2D array; out-of-range lanes read `[0, 0, 0, 0]`.
    #[allow(clippy::too_many_arguments)]
    pub fn texel_fetch_2d_array_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, _)) = self.get_slot(slot) else {
            *out = [Lane16::zero(); 4];
            return;
        };
        let levels = tex.faces.first().filter(|l| !l.is_empty());
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let xs = x.0[q].to_f32s();
            let ys = y.0[q].to_f32s();
            let ls = layer.0[q].to_f32s();
            let lods = lod.0[q].to_f32s();
            let lanes = core::array::from_fn(|l| {
                let level = levels.and_then(|levels| {
                    let idx = if lods[l].is_finite() {
                        (round_nonneg(lods[l]) as usize).min(levels.len() - 1)
                    } else {
                        0
                    };
                    levels.get(idx)
                });
                let layer_idx = if ls[l].is_finite() {
                    round_nonneg(ls[l]) as i64 as usize
                } else {
                    usize::MAX
                };
                let c = match level {
                    Some(level) => fetch_layer_texel(level, layer_idx, xs[l] as i64, ys[l] as i64),
                    None => [0.0; 4],
                };
                Lane4::from_f32s(c[0], c[1], c[2], c[3])
            });
            write_quad_into(out, q, Lane4::transpose4(lanes));
        }
    }

    /// Exact `texelFetch` for a 3D texture; out-of-range lanes read `[0, 0, 0, 0]`.
    #[allow(clippy::too_many_arguments)]
    pub fn texel_fetch_3d_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, _)) = self.get_slot(slot) else {
            *out = [Lane16::zero(); 4];
            return;
        };
        let levels = tex.faces.first().filter(|l| !l.is_empty());
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let xs = x.0[q].to_f32s();
            let ys = y.0[q].to_f32s();
            let zs = z.0[q].to_f32s();
            let lods = lod.0[q].to_f32s();
            let lanes = core::array::from_fn(|l| {
                let level = levels.and_then(|levels| {
                    let idx = if lods[l].is_finite() {
                        (round_nonneg(lods[l]) as usize).min(levels.len() - 1)
                    } else {
                        0
                    };
                    levels.get(idx)
                });
                let c = match level {
                    Some(level) => fetch_3d_texel(level, xs[l] as i64, ys[l] as i64, zs[l] as i64),
                    None => [0.0; 4],
                };
                Lane4::from_f32s(c[0], c[1], c[2], c[3])
            });
            write_quad_into(out, q, Lane4::transpose4(lanes));
        }
    }

    /// Dimensions of the 3D texture bound to `slot` at mip `lod`.
    pub fn texture_size_3d(&self, slot: usize, lod: i32) -> (u32, u32, u32) {
        let Some((tex, _)) = self.get_slot(slot) else {
            return (1, 1, 1);
        };
        let Some(levels) = tex.faces.first().filter(|l| !l.is_empty()) else {
            return (1, 1, 1);
        };
        let idx = (lod.max(0) as usize).min(levels.len() - 1);
        let Some(level) = levels.get(idx) else {
            return (1, 1, 1);
        };
        (level.width, level.height, level.depth.max(1))
    }
}

impl Default for BoundSamplers<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Delegating sampler that shifts every implicit 2D/cube LOD by [`SUPER_QUAD_LOD_BIAS`], so
/// the VM recovers the true screen-space level from 2-pixel-spaced super-quad lane centres.
/// Every explicit-LOD and unfiltered path forwards unchanged.
pub struct CoarseLodSampler<'a> {
    inner: &'a dyn TextureSampler,
}

impl<'a> CoarseLodSampler<'a> {
    pub fn new(inner: &'a dyn TextureSampler) -> Self {
        Self { inner }
    }
}

impl TextureSampler for CoarseLodSampler<'_> {
    fn any_mip_or_dual_filter(&self) -> bool {
        self.inner.any_mip_or_dual_filter()
    }

    fn sample_2d_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_16_biased(sampler, u, v, active, out, SUPER_QUAD_LOD_BIAS);
    }

    fn sample_2d_lod_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_2d_lod_16(sampler, u, v, lod, active, out);
    }

    fn sample_cube_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_cube_16_biased(sampler, x, y, z, active, out, SUPER_QUAD_LOD_BIAS);
    }

    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d(sampler, u, v)
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d_lod(sampler, u, v, lod)
    }

    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        self.inner.sample_cube(sampler, x, y, z)
    }

    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.texel_fetch_2d(sampler, x, y, lod)
    }

    fn texel_fetch_2d_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_2d_16(sampler, x, y, lod, active, out);
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        self.inner.texture_size_2d(sampler, lod)
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_cube_lod_16(slot, x, y, z, lod, active, out);
    }

    fn sample_2d_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.inner.sample_2d_shadow_16(slot, u, v, ref_z, active)
    }

    fn sample_2d_array_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_array_16(slot, u, v, layer, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_2d_array_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_array_lod_16(slot, u, v, layer, lod, active, out);
    }

    fn sample_3d_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_3d_16(slot, u, v, w, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_3d_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_3d_lod_16(slot, u, v, w, lod, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_2d_array_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_2d_array_16(slot, x, y, layer, lod, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_3d_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_3d_16(slot, x, y, z, lod, active, out);
    }

    fn texture_size_3d(&self, slot: usize, lod: i32) -> (u32, u32, u32) {
        self.inner.texture_size_3d(slot, lod)
    }
}

/// Fills the unbound or empty-texture default: `(0, 0, 0, 1)` on active quads, zero elsewhere.
#[cold]
#[inline(never)]
fn fill_missing(active: &Lane16, out: &mut [Lane16; 4]) {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    for q in 0..4 {
        let alpha = if active.0[q].mask_any() { one } else { zero };
        out[0].0[q] = zero;
        out[1].0[q] = zero;
        out[2].0[q] = zero;
        out[3].0[q] = alpha;
    }
}

/// Packs the four quads' active bits into a mask, so the hot paths test it once.
#[inline(always)]
fn active_mask(active: &Lane16) -> u8 {
    active.quad_mask()
}

/// Zeroes the quads a mask marks inactive, keeping the batch contract without clearing
/// all 256 bytes of `out` on the all-active hot path. Outlined so the zero vector stays
/// out of the caller's live range across its later calls.
#[inline(never)]
fn clear_inactive_mask(qm: u8, out: &mut [Lane16; 4]) {
    if qm == 0xF {
        return;
    }
    let zero = Lane4::zero();
    let mut clear = |q: usize| {
        out[0].0[q] = zero;
        out[1].0[q] = zero;
        out[2].0[q] = zero;
        out[3].0[q] = zero;
    };
    if qm & 1 == 0 {
        clear(0);
    }
    if qm & 2 == 0 {
        clear(1);
    }
    if qm & 4 == 0 {
        clear(2);
    }
    if qm & 8 == 0 {
        clear(3);
    }
}

/// Active-quad mask with a branchless all-active test, clearing inactive quads as needed.
#[inline(always)]
fn active_mask_clear(active: &Lane16, out: &mut [Lane16; 4]) -> u8 {
    if active.mask_all() {
        return 0xF;
    }
    let qm = active_mask(active);
    clear_inactive_mask(qm, out);
    qm
}

/// Writes one quad's RGBA lanes into `out`.
#[inline(always)]
fn write_quad_into(out: &mut [Lane16; 4], q: usize, color: [Lane4; 4]) {
    // Every caller passes `0..4`; the mask hands the optimizer the bound, so the four stores
    // stay check-free and no panic path survives into the kernels.
    let q = q & 3;
    out[0].0[q] = color[0];
    out[1].0[q] = color[1];
    out[2].0[q] = color[2];
    out[3].0[q] = color[3];
}

/// Writes `a + (b - a) * f` for each channel of quad `q`, straight into `out`.
/// Kept unfused: the batch and per-quad kernels are asserted bit-identical, and the scalar
/// reference (`lerp4`) rounds the multiply and the add separately.
#[inline(always)]
fn write_lerp_into(out: &mut [Lane16; 4], q: usize, a: [Lane4; 4], b: [Lane4; 4], f: Lane4) {
    // Every caller passes `0..4`; the mask hands the optimizer the bound.
    let q = q & 3;
    out[0].0[q] = a[0].add(b[0].sub(a[0]).mul(f));
    out[1].0[q] = a[1].add(b[1].sub(a[1]).mul(f));
    out[2].0[q] = a[2].add(b[2].sub(a[2]).mul(f));
    out[3].0[q] = a[3].add(b[3].sub(a[3]).mul(f));
}

/// Blends quad `q` in place from `a` to its current value with `a + (b - a) * f`.
#[inline(always)]
fn write_lerp_into_self(out: &mut [Lane16; 4], q: usize, a: [Lane4; 4], f: Lane4) {
    let q = q & 3;
    out[0].0[q] = a[0].add(out[0].0[q].sub(a[0]).mul(f));
    out[1].0[q] = a[1].add(out[1].0[q].sub(a[1]).mul(f));
    out[2].0[q] = a[2].add(out[2].0[q].sub(a[2]).mul(f));
    out[3].0[q] = a[3].add(out[3].0[q].sub(a[3]).mul(f));
}

/// Reads quad `q` of a 16-wide color back into the 4-wide form the kernels take.
#[inline(always)]
fn quad_color(out: &[Lane16; 4], q: usize) -> [Lane4; 4] {
    [out[0].0[q], out[1].0[q], out[2].0[q], out[3].0[q]]
}

/// True when quad `q` shares the uniform `(filter, lo, hi)` plan or is inactive.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn same_level_plan(
    qm: u8,
    q: usize,
    mag_bits: u8,
    lo: u32,
    hi: u32,
    filter: FilterMode,
    low: usize,
    high: usize,
    state: &SamplerState,
) -> bool {
    qm & (1 << (q & 3)) == 0
        || (mip_filter(mag_bits, q, state) == filter
            && packed_level_at(lo, q) == low
            && packed_level_at(hi, q) == high)
}

/// Cold divergent-level arm of [`sample_2d_mip_16`]: groups quads by `(filter, lo, hi)`
/// and samples each group straight into `out`; false hands the batch to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_mip_16_divergent(
    kind: GatherKind,
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    frac: Lane4,
    out: &mut [Lane16; 4],
) -> bool {
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        // Every active quad that shares this group's level pair and filter, in one mask.
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let Some(low) = levels.get(key.1).and_then(|l| fast_level(kind, l, state)) else {
            return false;
        };
        let high = if key.1 == key.2 {
            None
        } else {
            match levels.get(key.2).and_then(|l| fast_level(kind, l, state)) {
                Some(high) => Some(high),
                None => return false,
            }
        };
        for q in 0..4 {
            if group & (1 << q) == 0 {
                continue;
            }
            let Some(high) = high else {
                fast_level_color_into_at(&low, key.0, u, v, out, q);
                continue;
            };
            // The low level blends into a 4-lane color, the high level lands in `out`, then
            // one lerp: the same `a + (b - a) * f` the 16-wide batch path applies.
            let f = Lane4::splat_f32(lane_f32(frac, q));
            blend_quad_two_levels(&low, &high, key.0, u, v, q, f, out);
        }
    }
    true
}

/// Blends a 16-wide high-level batch over `out` with the per-quad fraction `frac`.
#[inline(always)]
fn blend_level_batches_into(out: &mut [Lane16; 4], high: &[Lane16; 4], qm: u8, frac: Lane4) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let f = Lane4::splat_f32(lane_f32(frac, q));
        for c in 0..4 {
            let a = out[c].0[q];
            let b = high[c].0[q];
            out[c].0[q] = a.add(b.sub(a).mul(f));
        }
    }
}

/// Uniform-level arm of [`sample_2d_mip_16`]; false hands the batch to the slow path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_mip_16_uniform(
    kind: GatherKind,
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    filter: FilterMode,
    low_level: usize,
    high_level: usize,
    frac: Lane4,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(low) = levels.get(low_level) else {
        return false;
    };
    if low_level == high_level {
        return sample_fast_level_4quads(kind, low, state, filter, u, v, qm, out);
    }
    let Some(high) = levels.get(high_level) else {
        return false;
    };
    let (Some(low), Some(high)) = (fast_level(kind, low, state), fast_level(kind, high, state))
    else {
        return false;
    };
    // Both levels run through the 16-wide kernels, then blend with unfused `a + (b - a) * f`.
    fast_level_quads(&low, filter, u, v, qm, out);
    let mut high_out = [Lane16::zero(); 4];
    fast_level_quads(&high, filter, u, v, qm, &mut high_out);
    blend_level_batches_into(out, &high_out, qm, frac);
    true
}

/// Mipmapped RGBA8 sampling for all four quads, called directly from `sample_2d_16` so
/// neither an indirect call nor the cold path's frame sits on the hot path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_mip_16(
    kind: GatherKind,
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let (w, h) = base;
    if qm == 0 {
        return;
    }
    let max = levels.len().saturating_sub(1);
    // One rho per active quad, so the LOD vector is built once for the whole batch.
    let mag_rho_sq = state.mag_rho_sq();
    let (w_f, h_f) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
    let mut magnified = state.min_lod <= 0.0;
    let (mut r0, mut r1, mut r2, mut r3) = (1.0f32, 1.0f32, 1.0f32, 1.0f32);
    if qm & 1 != 0 {
        let r = quad_rho_sq_scaled(u.0[0], v.0[0], w_f, h_f);
        r0 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 2 != 0 {
        let r = quad_rho_sq_scaled(u.0[1], v.0[1], w_f, h_f);
        r1 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 4 != 0 {
        let r = quad_rho_sq_scaled(u.0[2], v.0[2], w_f, h_f);
        r2 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 8 != 0 {
        let r = quad_rho_sq_scaled(u.0[3], v.0[3], w_f, h_f);
        r3 = r;
        magnified &= r <= mag_rho_sq;
    }
    if magnified {
        let Some(first) = levels.first() else {
            return sample_2d_16_slow(state, levels, u, v, active, out);
        };
        if !sample_fast_level_4quads(kind, first, state, state.mag_filter, u, v, qm, out) {
            sample_2d_16_slow(state, levels, u, v, active, out);
        }
        return;
    }
    let lod = quad_log2(Lane4::from_f32s(r0, r1, r2, r3))
        .mul(Lane4::splat_f32(0.5))
        .add(Lane4::splat_f32(state.lod_bias))
        .max(Lane4::splat_f32(state.min_lod))
        .min(Lane4::splat_f32(state.max_lod))
        // `f32::MAX` keeps an infinite rho finite, as the scalar `fast_log2_f32` did.
        .min(Lane4::splat_f32(f32::MAX));
    let (lo, hi, frac) = mip_levels_4(lod, state.mip_filter, max);
    // `lod <= 0` (or a non-finite one) selects the mag filter, as `sample_levels_quad` does.
    let mag_bits = mag_bits_4(lod);
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = uniform_mip_plan(qm, lo, hi, mag_bits, first, low_level, high_level, state);
    if !uniform {
        if !sample_2d_mip_16_divergent(kind, levels, state, u, v, qm, lo, hi, mag_bits, frac, out) {
            sample_2d_16_slow(state, levels, u, v, active, out);
        }
        return;
    }
    if !sample_2d_mip_16_uniform(
        kind,
        levels,
        state,
        u,
        v,
        qm,
        only_filter,
        low_level,
        high_level,
        frac,
        out,
    ) {
        sample_2d_16_slow(state, levels, u, v, active, out);
    }
}

/// Uniform-level arm of [`sample_2d_lod_16_fast`]; false hands off to the slow path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_16_fast_uniform(
    kind: GatherKind,
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    filter: FilterMode,
    low_level: usize,
    high_level: usize,
    max_f: f32,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(low) = levels.get(low_level) else {
        return false;
    };
    if low_level == high_level {
        return sample_fast_level_4quads(kind, low, state, filter, u, v, qm, out);
    }
    let Some(high) = levels.get(high_level) else {
        return false;
    };
    let (Some(low), Some(high)) = (fast_level(kind, low, state), fast_level(kind, high, state))
    else {
        return false;
    };
    // One 16-wide low tap, then a per-quad high tap and blend straight into `out`;
    // same kernels and unfused `a + (b - a) * f`, with no 256-byte scratch array.
    fast_level_quads(&low, filter, u, v, qm, out);
    blend_lod_quads_over_out(&high, filter, u, v, lod, qm, low_level, state, max_f, out);
    true
}

/// Fast 16-wide explicit-LOD RGBA8 path; false hands the batch to the per-lane sampler.
#[inline(never)]
#[allow(clippy::needless_range_loop)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_16_fast(
    kind: GatherKind,
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = levels.len().saturating_sub(1);
    let max_f = max as f32;
    // POM and steep-POM fetch at `lod <= 0`: one mag-filtered level-0 kernel for the whole
    // batch, with no per-lane clamp, level select, or blend.
    if state.base_level == 0 && state.min_lod <= 0.0 && lod_le_zero(lod, qm) {
        let Some(level) = levels.first() else {
            return false;
        };
        return sample_fast_level_4quads(kind, level, state, state.mag_filter, u, v, qm, out);
    }
    // A uniform positive integer LOD is one level in every mip mode, so it needs no blend.
    if state.mip_filter != MipFilterMode::None {
        if let Some(idx) = uniform_integer_lod(lod, qm, state, max) {
            let Some(level) = levels.get(idx) else {
                return false;
            };
            return sample_fast_level_4quads(kind, level, state, state.min_filter, u, v, qm, out);
        }
    }
    let Some((lo, hi, mag_bits)) = lod_plan_4quads(lod, state.mip_filter, state, max, qm) else {
        return false;
    };
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = same_level_plan(
        qm,
        0,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        1,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        2,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        3,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    );
    if !uniform {
        return sample_2d_lod_16_fast_divergent(
            kind, levels, state, u, v, lod, qm, lo, hi, mag_bits, max, out,
        );
    }
    sample_2d_lod_16_fast_uniform(
        kind,
        levels,
        state,
        u,
        v,
        lod,
        qm,
        only_filter,
        low_level,
        high_level,
        max_f,
        out,
    )
}

/// Cold divergent-level arm of [`sample_2d_lod_16_fast`]; false hands off to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_16_fast_divergent(
    kind: GatherKind,
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    max: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let mut low = None;
        if !fast_level_at_into(kind, levels, key.1, state, &mut low) {
            return false;
        }
        let Some(low) = &low else {
            return false;
        };
        let mut high = None;
        if key.1 != key.2 && !fast_level_at_into(kind, levels, key.2, state, &mut high) {
            return false;
        }
        for q in 0..4 {
            if group & (1 << q) == 0 {
                continue;
            }
            match &high {
                None => fast_level_color_into_at(low, key.0, u, v, out, q),
                Some(high) => {
                    sample_2d_lod_16_divergent_blend(
                        low, high, key.0, u, v, lod, q, key.1, state, max, out,
                    );
                }
            }
        }
    }
    true
}

/// Fast 16-wide explicit-LOD POT RGBA8 path; false hands the batch to the per-lane sampler.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_pot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    sample_2d_lod_16_fast(GatherKind::Pot, levels, state, u, v, lod, qm, out)
}

/// Fast 16-wide explicit-LOD NPOT RGBA8 path; false hands the batch to the per-lane sampler.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_npot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    sample_2d_lod_16_fast(GatherKind::Npot, levels, state, u, v, lod, qm, out)
}

/// Mipmapped POT RGBA8 batch: the base-level kernels `sample_2d_16` calls directly.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_mip_pot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    sample_2d_mip_16(GatherKind::Pot, levels, state, base, u, v, qm, active, out);
}

/// Mipmapped NPOT RGBA8 batch, on the same kernels with a row-major gather.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_mip_npot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    sample_2d_mip_16(GatherKind::Npot, levels, state, base, u, v, qm, active, out);
}

/// Per-lane explicit-LOD fallback for one batch, used when a quad straddles mip levels.
#[cold]
#[inline(never)]
fn sample_2d_lod_16_quads(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    out: &mut [Lane16; 4],
    qm: u8,
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let color = tex.sample_2d_lod(state, u.0[q], v.0[q], lod.0[q]);
        write_quad_into(out, q, color);
    }
}

/// Four-lane `log2` over the same scalar port `fast_log2_f32` the per-quad LOD uses, so the
/// batch and the reference agree bit for bit on every target.
#[inline(always)]
fn quad_log2(x: Lane4) -> Lane4 {
    let v = x.to_f32s();
    Lane4::from_f32s(
        fast_log2_f32(v[0]),
        fast_log2_f32(v[1]),
        fast_log2_f32(v[2]),
        fast_log2_f32(v[3]),
    )
}

/// Lane `q` of a `Lane4` as a scalar, with `q` masked into range.
#[inline(always)]
fn lane_f32(x: Lane4, q: usize) -> f32 {
    let v = x.to_f32s();
    match q & 3 {
        0 => v[0],
        1 => v[1],
        2 => v[2],
        _ => v[3],
    }
}

/// Packs four per-quad level indices (`0..32`) into one `u32`, one byte per quad.
#[inline(always)]
fn pack_levels4(levels: Lane4) -> u32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Callers clamp to `0..=max` and zero non-positive lanes, so the trunc is exact.
        let i = crate::math::trunc_i32_bounded_v128(levels.0);
        let packed = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12>(i, i);
        i32x4_extract_lane::<0>(packed) as u32
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v = levels.to_f32s();
        let b = |i: usize| (v[i] as u32) & 0xff;
        b(0) | (b(1) << 8) | (b(2) << 16) | (b(3) << 24)
    }
}

/// `bit q` set when quad `q`'s LOD is non-finite or `<= 0`, selecting the mag filter.
#[inline(always)]
fn mag_bits_4(lod: Lane4) -> u8 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let zero = Lane4::zero();
        lod.le(zero).or(lod.ne(lod)).bitmask() as u8
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let l = lod.to_f32s();
        let mut bits = 0u8;
        for q in 0..4 {
            if !l[q].is_finite() || l[q] <= 0.0 {
                bits |= 1 << q;
            }
        }
        bits
    }
}

/// True when every active quad shares one `(filter, low, high)` mip plan.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn uniform_mip_plan(
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    first: usize,
    low_level: usize,
    high_level: usize,
    state: &SamplerState,
) -> bool {
    let filter_ok = state.min_filter == state.mag_filter || {
        let first_bit = (mag_bits >> (first & 3)) & 1;
        let expected = if first_bit != 0 { qm } else { 0 };
        (mag_bits & qm) == expected
    };
    let active_bytes = ((qm & 1) as u32)
        | (((qm >> 1) & 1) as u32) << 8
        | (((qm >> 2) & 1) as u32) << 16
        | (((qm >> 3) & 1) as u32) << 24;
    let byte_mask = active_bytes * 0xff;
    let low_splat = (low_level as u32) * 0x0101_0101;
    let high_splat = (high_level as u32) * 0x0101_0101;
    filter_ok && ((lo ^ low_splat) & byte_mask) == 0 && ((hi ^ high_splat) & byte_mask) == 0
}

/// Extracts quad `q`'s level index from the packed four-byte form.
#[inline(always)]
fn packed_level_at(packed: u32, q: usize) -> usize {
    ((packed >> ((q & 3) * 8)) & 0xff) as usize
}

/// Filter chosen for quad `q` from the mag-bit mask and the sampler's two filters.
#[inline(always)]
fn mip_filter(mag_bits: u8, q: usize, state: &SamplerState) -> FilterMode {
    if mag_bits & (1 << (q & 3)) != 0 {
        state.mag_filter
    } else {
        state.min_filter
    }
}

/// Per-quad explicit-LOD plan: `(mag, lo, hi)`; `None` when lanes straddle a level.
/// The state pointer is opaque to the caller so the LOD clamp bounds stay inside this
/// leaf instead of occupying spill slots in [`lod_plan_4quads`]'s loop.
#[inline(never)]
fn lod_quad_plan(
    lod: Lane4,
    mip: MipFilterMode,
    state: &SamplerState,
    max: usize,
) -> Option<(bool, u8, u8)> {
    let state = core::hint::black_box(state);
    let max_f = max as f32;
    let l0 = state.clamp_lod(lane_f32(lod, 0));
    let l1 = state.clamp_lod(lane_f32(lod, 1));
    let l2 = state.clamp_lod(lane_f32(lod, 2));
    let l3 = state.clamp_lod(lane_f32(lod, 3));
    let mag = |l: f32| !l.is_finite() || l <= 0.0;
    let (m0, m1, m2, m3) = (mag(l0), mag(l1), mag(l2), mag(l3));
    if m0 || m1 || m2 || m3 {
        // A quad that straddles `lod == 0` samples level 0 with both filters per lane.
        if !(m0 && m1 && m2 && m3) {
            return None;
        }
        return Some((true, 0, 0));
    }
    let (c0, c1, c2, c3) = (l0.min(max_f), l1.min(max_f), l2.min(max_f), l3.min(max_f));
    match mip {
        MipFilterMode::None => Some((false, 0, 0)),
        MipFilterMode::Nearest => {
            let i0 = (round_nonneg(c0) as usize).min(max);
            let i1 = (round_nonneg(c1) as usize).min(max);
            let i2 = (round_nonneg(c2) as usize).min(max);
            let i3 = (round_nonneg(c3) as usize).min(max);
            if i0 != i1 || i0 != i2 || i0 != i3 {
                return None;
            }
            Some((false, i0 as u8, i0 as u8))
        }
        MipFilterMode::Linear => {
            let i0 = (c0.floor() as usize).min(max);
            let i1 = (c1.floor() as usize).min(max);
            let i2 = (c2.floor() as usize).min(max);
            let i3 = (c3.floor() as usize).min(max);
            if i0 != i1 || i0 != i2 || i0 != i3 {
                return None;
            }
            Some((false, i0 as u8, (i0 + 1).min(max) as u8))
        }
    }
}

/// Plans all four quads' explicit-LOD `(lo, hi, mag_bits)`; `None` when a quad straddles.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn lod_plan_4quads(
    lod: &Lane16,
    mip: MipFilterMode,
    state: &SamplerState,
    max: usize,
    qm: u8,
) -> Option<(u32, u32, u8)> {
    let mut lo = 0u32;
    let mut hi = 0u32;
    let mut mag_bits = 0u8;
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((mag, l, h)) = lod_quad_plan(lod.0[q], mip, state, max) else {
            return None;
        };
        if mag {
            mag_bits |= 1 << q;
            continue;
        }
        let shift = (q & 3) * 8;
        lo |= (l as u32) << shift;
        hi |= (h as u32) << shift;
    }
    Some((lo, hi, mag_bits))
}

/// Per-lane fraction of an explicit-LOD quad between `low` and the next level.
#[inline(never)]
fn lod_quad_frac(lod: Lane4, low: usize, state: &SamplerState, max_f: f32) -> Lane4 {
    let state = core::hint::black_box(state);
    let c0 = state.clamp_lod(lane_f32(lod, 0)).min(max_f);
    let c1 = state.clamp_lod(lane_f32(lod, 1)).min(max_f);
    let c2 = state.clamp_lod(lane_f32(lod, 2)).min(max_f);
    let c3 = state.clamp_lod(lane_f32(lod, 3)).min(max_f);
    let low_f = low as f32;
    Lane4::from_f32s(c0 - low_f, c1 - low_f, c2 - low_f, c3 - low_f)
}

/// `(lo, hi, frac)` per quad for one batch LOD vector, matching `mip_levels` lane for lane.
#[inline(always)]
fn mip_levels_4(lod: Lane4, mip: MipFilterMode, max: usize) -> (u32, u32, Lane4) {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let top = Lane4::splat_f32(max as f32);
    // Non-finite and non-positive LODs select level 0, as `mip_levels` does.
    let positive = lod.gt(zero);
    let l = Lane4::select(positive, lod.max(zero).min(top), zero);
    let (lo, hi, frac) = match mip {
        MipFilterMode::None => (zero, zero, zero),
        MipFilterMode::Nearest => {
            let t = l.trunc();
            let bump = l.sub(t).ge(Lane4::splat_f32(0.5));
            let idx = t.add(Lane4::select(bump, one, zero)).min(top);
            (idx, idx, zero)
        }
        MipFilterMode::Linear => {
            let lo = l.floor();
            let hi = Lane4::select(positive, lo.add(one).min(top), lo);
            (lo, hi, l.sub(lo))
        }
    };
    (pack_levels4(lo), pack_levels4(hi), frac)
}

/// True when every active lane's explicit LOD is `<= 0`, the POM magnification case.
#[inline(always)]
fn lod_le_zero(lod: &Lane16, qm: u8) -> bool {
    let zero = Lane4::zero();
    (0..4).all(|q| qm & (1 << q) == 0 || lod.0[q].le(zero).mask_all())
}

/// The one positive integer LOD every active lane clamps to, for the uniform-level bypass.
#[inline(always)]
fn uniform_integer_lod(lod: &Lane16, qm: u8, state: &SamplerState, max: usize) -> Option<usize> {
    let mut level: Option<usize> = None;
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let l = lod.0[q].to_f32s().map(|v| state.clamp_lod(v));
        let first = l[0];
        // A positive integer selects one level in every mip mode: `Nearest` rounds to it and
        // `Linear` blends it with the next at weight 0.
        if !(first.is_finite() && first >= 1.0) || first.trunc() != first {
            return None;
        }
        if l.iter().any(|&v| v != first) {
            return None;
        }
        let idx = (first as usize).min(max);
        match level {
            Some(p) if p != idx => return None,
            _ => level = Some(idx),
        }
    }
    level
}

/// One quad's trilinear POT linear sample written into `out[q]`; false when a level
/// is not POT RGBA8 with fast wraps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_trilinear_pot_quad_into(
    levels: &[MipLevel],
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    lod: f32,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some(max) = levels.len().checked_sub(1) else {
        return false;
    };
    let l = if !lod.is_finite() || lod <= 0.0 {
        0.0
    } else {
        lod.min(max as f32)
    };
    let lo = (l.floor() as usize).min(max);
    let hi = if !lod.is_finite() || lod <= 0.0 {
        lo
    } else {
        (lo + 1).min(max)
    };
    let Some(low) = levels.get(lo).and_then(|level| pot_u8_linear(level, state)) else {
        return false;
    };
    if lo == hi {
        low.linear_into(u, v, out, q);
        return true;
    }
    let Some(high) = levels.get(hi).and_then(|level| pot_u8_linear(level, state)) else {
        return false;
    };
    let a = low.linear(u, v);
    high.linear_into(u, v, out, q);
    let f = Lane4::splat_f32(l - lo as f32);
    write_lerp_into(out, q, a, quad_color(out, q), f);
    true
}

/// Per-lane mixed-filter level-0 sampling into `out[q]`, outlined off the fast wrapper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level0_lanes_filtered_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let us = u.to_f32s();
    let vs = v.to_f32s();
    let mag = state.mag_rho();
    let use_min = quad_use_min::<false>(&us, &vs, width, height, mag);
    let mut lanes = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut lanes, lane);
    }
    write_quad_into(out, q, lanes_from(lanes));
}

/// `sample_level0_quad` for one lane quad, writing `out[q]` without a return array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level0_lanes_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if state.min_filter == state.mag_filter {
        sample_level_lanes_into(
            level,
            u,
            v,
            state.min_filter,
            state.wrap_s,
            state.wrap_t,
            out,
            q,
        );
        return;
    }
    sample_level0_lanes_filtered_into(level, state, u, v, width, height, out, q);
}

/// Per-lane mixed-filter single-level sampling into `out[q]`, outlined off the fast wrapper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_single_level_lanes_filtered_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    let us = u.to_f32s();
    let vs = v.to_f32s();
    let mag_rho = state.mag_rho();
    let use_min = quad_use_min::<true>(&us, &vs, width, height, mag_rho);
    if use_min == 0 {
        sample_level_lanes_into_usvs(level, &us, &vs, state.mag_filter, wrap_s, wrap_t, out, q);
        return;
    }
    if use_min == 0xF {
        sample_level_lanes_into_usvs(level, &us, &vs, state.min_filter, wrap_s, wrap_t, out, q);
        return;
    }
    let mut lanes = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut lanes, lane);
    }
    write_quad_into(out, q, lanes_from(lanes));
}

/// `sample_single_level_quad` for one lane quad, writing `out[q]` without a return array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_single_level_lanes_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if state.min_filter == state.mag_filter {
        sample_level_lanes_into(
            level,
            u,
            v,
            state.mag_filter,
            state.wrap_s,
            state.wrap_t,
            out,
            q,
        );
        return;
    }
    sample_single_level_lanes_filtered_into(level, state, u, v, width, height, out, q);
}

/// `sample_levels_quad` for one lane quad, writing `out[q]` without a return array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_levels_lanes_into(
    levels: &[MipLevel],
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    lod: f32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    let Some(first) = levels.first() else {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    };
    let lod = state.clamp_lod(lod);
    let color = if !lod.is_finite() || lod <= 0.0 {
        sample_level_lanes(first, u, v, state.mag_filter, wrap_s, wrap_t)
    } else {
        let max_level = levels.len().saturating_sub(1);
        let l = lod.min(max_level as f32);
        match state.mip_filter {
            MipFilterMode::None => {
                sample_level_lanes(first, u, v, state.min_filter, wrap_s, wrap_t)
            }
            MipFilterMode::Nearest => {
                let idx = (round_nonneg(l) as usize).min(max_level);
                match levels.get(idx) {
                    Some(level) => {
                        sample_level_lanes(level, u, v, state.min_filter, wrap_s, wrap_t)
                    }
                    None => [Lane4::zero(); 4],
                }
            }
            MipFilterMode::Linear => {
                let lo = (l.floor() as usize).min(max_level);
                let hi = (lo + 1).min(max_level);
                match levels.get(lo) {
                    None => [Lane4::zero(); 4],
                    Some(low) if hi == lo => {
                        sample_level_lanes(low, u, v, state.min_filter, wrap_s, wrap_t)
                    }
                    Some(low) => match levels.get(hi) {
                        None => sample_level_lanes(low, u, v, state.min_filter, wrap_s, wrap_t),
                        Some(high) => {
                            let f = Lane4::splat_f32(l - lo as f32);
                            sample_level_lanes_blend(
                                low,
                                high,
                                u,
                                v,
                                state.min_filter,
                                wrap_s,
                                wrap_t,
                                f,
                            )
                        }
                    },
                }
            }
        }
    };
    write_quad_into(out, q, color);
}

/// Implicit LOD of one slow-path quad, outlined so the slow loop keeps no vector log2.
#[inline(never)]
fn sample_2d_16_slow_lod(state: &SamplerState, u: Lane4, v: Lane4, w: u32, h: u32) -> f32 {
    state.implicit_lod(u, v, w, h)
}

/// Implicit LOD of quad `q` loaded from the 16-lane inputs, keeping the load out of the
/// slow loop's frame.
#[inline(never)]
fn sample_2d_16_slow_lod_quad(
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    q: usize,
    w: u32,
    h: u32,
) -> f32 {
    let q = q & 3;
    sample_2d_16_slow_lod(state, u.0[q], v.0[q], w, h)
}

/// One NPOT linear quad written straight into `out`, loaded from the 16-lane inputs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_slow_npot_quad(
    pixels: &[[u8; 4]],
    w: usize,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    sample_u8_linear_npot_quad_into(pixels, w, h, u.0[q], v.0[q], ws, wt, out, q);
}

/// One trilinear POT quad written straight into `out`, loaded from the 16-lane inputs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_slow_trilinear_quad(
    state: &SamplerState,
    levels: &[MipLevel],
    w: u32,
    h: u32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    let (uq, vq) = (u.0[q], v.0[q]);
    let lod = sample_2d_16_slow_lod(state, uq, vq, w, h);
    if !sample_u8_trilinear_pot_quad_into(levels, state, uq, vq, lod, out, q) {
        sample_levels_lanes_into(levels, state, uq, vq, lod, out, q);
    }
}

/// One general fallback quad written straight into `out`, loaded from the 16-lane inputs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_slow_fallback_quad(
    level: &MipLevel,
    levels: &[MipLevel],
    state: &SamplerState,
    w: u32,
    h: u32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    let (uq, vq) = (u.0[q], v.0[q]);
    if state.mip_filter == MipFilterMode::None {
        sample_level0_lanes_into(level, state, uq, vq, w, h, out, q);
    } else if levels.len() <= 1 {
        sample_single_level_lanes_into(level, state, uq, vq, w, h, out, q);
    } else {
        let lod = sample_2d_16_slow_lod(state, uq, vq, w, h);
        sample_levels_lanes_into(levels, state, uq, vq, lod, out, q);
    }
}

/// Everything `sample_2d_16` does past the POT linear fast paths, outlined so the hot
/// sampler keeps no mip and NPOT temporaries in its frame.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_slow(
    state: &SamplerState,
    levels: &[MipLevel],
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let Some(level) = levels.first() else { return };
    let (w, h) = (level.width, level.height);
    let qm = active_mask(active);
    if state.min_filter == FilterMode::Linear
        && state.mag_filter == FilterMode::Linear
        && !level.is_srgb()
    {
        if let (TexelData::U8(bytes), Some(ws), Some(wt)) = (
            &level.data,
            FastWrap::new(axis_wrap(w, state.wrap_s)),
            FastWrap::new(axis_wrap(h, state.wrap_t)),
        ) {
            if state.mip_filter == MipFilterMode::None || levels.len() <= 1 {
                let pixels = bytes.as_chunks::<4>().0;
                for q in 0..4 {
                    if qm & (1 << q) == 0 {
                        continue;
                    }
                    sample_2d_16_slow_npot_quad(
                        pixels,
                        w as usize,
                        h,
                        ws.axis(),
                        wt.axis(),
                        u,
                        v,
                        out,
                        q,
                    );
                }
                return;
            }
            let mut level_index = None;
            let mut same = true;
            let max = levels.len() - 1;
            for q in 0..4 {
                if qm & (1 << q) == 0 {
                    continue;
                }
                let lod = sample_2d_16_slow_lod_quad(state, u, v, q, w, h);
                let index = batch_level(lod, state.mip_filter, max);
                match (level_index, index) {
                    (_, None) => {
                        same = false;
                        break;
                    }
                    (Some(a), Some(b)) if a != b => {
                        same = false;
                        break;
                    }
                    (_, Some(b)) => level_index = Some(b),
                }
            }
            if same {
                if let Some(selected) = level_index.and_then(|i| levels.get(i)) {
                    let (sw, sh) = (selected.width, selected.height);
                    if let (TexelData::U8(data), Some(sws), Some(swt)) = (
                        &selected.data,
                        FastWrap::new(axis_wrap(sw, state.wrap_s)),
                        FastWrap::new(axis_wrap(sh, state.wrap_t)),
                    ) {
                        if sw.is_power_of_two() && sh.is_power_of_two() {
                            sample_u8_linear_pot_4quads(
                                data.as_chunks::<4>().0,
                                sw,
                                sh,
                                sws,
                                swt,
                                u,
                                v,
                                qm,
                                out,
                            );
                            return;
                        }
                    }
                }
            }
            if state.mip_filter == MipFilterMode::Linear
                && w.is_power_of_two()
                && h.is_power_of_two()
            {
                for q in 0..4 {
                    if qm & (1 << q) == 0 {
                        continue;
                    }
                    sample_2d_16_slow_trilinear_quad(state, levels, w, h, u, v, out, q);
                }
                return;
            }
        }
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        sample_2d_16_slow_fallback_quad(level, levels, state, w, h, u, v, out, q);
    }
}

impl TextureSampler for BoundSamplers<'_> {
    fn sample_2d_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_2d_16_at(sampler, u, v, active, out, 0.0);
    }

    fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
        let (tex, state) = self.get(sampler)?;
        resolve_fast_2d(tex, state)
    }

    fn sample_2d_16_biased(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        self.sample_2d_16_at(sampler, u, v, active, out, bias);
    }

    fn sample_2d_lod_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        if qm == 0 {
            return;
        }
        let Some((tex, state)) = self.get(sampler) else {
            for q in 0..4 {
                if qm & (1 << q) != 0 {
                    write_quad_into(out, q, opaque_black());
                }
            }
            return;
        };
        if let Some((levels, _)) = tex.level_window(0, state) {
            // A single-level F32/F16 texture (shadow map, HDR target) has one reachable level
            // for every LOD; with matching filters it takes the 16-wide float kernel.
            if levels.len() <= 1 && state.min_filter == state.mag_filter {
                if let Some(level) = levels.first() {
                    if sample_f32_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                        || sample_depth_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                        || sample_f16_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                    {
                        return;
                    }
                }
            }
            if !levels.iter().any(|l| l.is_srgb()) {
                // A mip chain keeps its base level's POT-ness, and a POT level never
                // resolves as NPOT (or the reverse), so the arm is picked once, not tried
                // twice: the failed arm used to redo the whole rho and level analysis.
                let pot = levels
                    .first()
                    .is_some_and(|l| l.width.is_power_of_two() && l.height.is_power_of_two());
                let sampled = if pot {
                    sample_2d_lod_pot_16(levels, state, u, v, lod, qm, out)
                } else {
                    sample_2d_lod_npot_16(levels, state, u, v, lod, qm, out)
                };
                if sampled {
                    return;
                }
            } else if sample_2d_lod_srgb_16(levels, state, u, v, lod, qm, out) {
                return;
            }
        }
        // A quad whose lanes floor to different levels keeps the per-lane sampler.
        sample_2d_lod_16_quads(tex, state, u, v, lod, out, qm);
    }

    fn sample_cube_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_cube_16_at(sampler, x, y, z, active, out, 0.0);
    }

    fn sample_cube_16_biased(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        self.sample_cube_16_at(sampler, x, y, z, active, out, bias);
    }

    fn any_mip_or_dual_filter(&self) -> bool {
        BoundSamplers::any_mip_or_dual_filter(self)
    }

    #[inline(always)]
    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, state)) => tex.sample_2d(state, u, v),
            None => opaque_black(),
        }
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, state)) => tex.sample_2d_lod(state, u, v, lod),
            None => opaque_black(),
        }
    }

    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, state)) => tex.sample_cube(state, x, y, z),
            None => opaque_black(),
        }
    }

    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, _)) => tex.texel_fetch_2d(x, y, lod),
            None => opaque_black(),
        }
    }

    /// Batches the unfiltered fetch: a uniform `lod == 0` on RGBA8 hoists level 0 once for
    /// all 16 lanes, and out-of-range texels read `[0, 0, 0, 0]` per ES 3.0 §8.9.2.
    #[inline(never)]
    fn texel_fetch_2d_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        if qm == 0 {
            return;
        }
        let Some((tex, _)) = self.get(sampler) else {
            // An unbound slot keeps the per-lane opaque-black default for active quads.
            for q in 0..4 {
                if qm & (1 << q) != 0 {
                    write_quad_into(out, q, opaque_black());
                }
            }
            return;
        };
        let zero_lod = (0..4).all(|q| qm & (1 << q) == 0 || lod.0[q].eq(Lane4::zero()).mask_all());
        // `texelFetch` indexes the stored levels directly, so this mirrors
        // `Texture::texel_fetch_2d` and hoists level 0 for all 16 lanes.
        let levels = tex
            .faces
            .first()
            .filter(|l| !l.is_empty())
            .map(Vec::as_slice);
        if zero_lod {
            if let Some(level) = levels.and_then(|l| l.first()) {
                // `RGBA32F` storage is 16 B per texel: the same batched fetch with no
                // normalization, which is what the float levels need.
                if let TexelData::F32(data) = &level.data {
                    if !level.is_srgb() {
                        let w = level.width as usize;
                        let h = level.height as usize;
                        let count = w.saturating_mul(h);
                        if count != 0 {
                            if let Some(pixels) = data.as_chunks::<4>().0.get(..count) {
                                for q in 0..4 {
                                    if qm & (1 << q) == 0 {
                                        continue;
                                    }
                                    let color = texel_fetch_f32_quad(pixels, w, h, x.0[q], y.0[q]);
                                    write_quad_into(out, q, color);
                                }
                                return;
                            }
                        }
                    }
                }
            }
            texel_fetch_2d_16_other(tex, levels, x, y, lod, true, qm, out);
            return;
        }
        texel_fetch_2d_16_other(tex, levels, x, y, lod, false, qm, out);
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        match self.get(sampler) {
            Some((tex, _)) => tex.size_at_lod(lod),
            None => (1.0, 1.0),
        }
    }

    fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        BoundSamplers::sample_cube_lod_16(self, slot, x, y, z, lod, active, out);
    }

    fn sample_2d_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        BoundSamplers::sample_2d_shadow_16(self, slot, u, v, ref_z, active)
    }

    fn sample_2d_array_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        BoundSamplers::sample_2d_array_16(self, slot, u, v, layer, active, out);
    }

    fn sample_2d_array_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        BoundSamplers::sample_2d_array_lod_16(self, slot, u, v, layer, lod, active, out);
    }

    fn sample_3d_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        BoundSamplers::sample_3d_16(self, slot, u, v, w, active, out);
    }

    fn sample_3d_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        BoundSamplers::sample_3d_lod_16(self, slot, u, v, w, lod, active, out);
    }

    fn texel_fetch_2d_array_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        BoundSamplers::texel_fetch_2d_array_16(self, slot, x, y, layer, lod, active, out);
    }

    fn texel_fetch_3d_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        BoundSamplers::texel_fetch_3d_16(self, slot, x, y, z, lod, active, out);
    }

    fn texture_size_3d(&self, slot: usize, lod: i32) -> (u32, u32, u32) {
        BoundSamplers::texture_size_3d(self, slot, lod)
    }
}

/// Nearest mip index for `lod`, matching the non-blending arm of `sample_levels_quad`.
#[inline(always)]
fn nearest_level(lod: f32, max: usize) -> usize {
    if !lod.is_finite() || lod <= 0.0 {
        return 0;
    }
    // `round` ties away from zero; on `l >= 0` the trunc form is exact and stays inline.
    let l = lod.min(max as f32);
    let t = l.trunc();
    ((t + if l - t >= 0.5 { 1.0 } else { 0.0 }) as usize).min(max)
}

/// The `(lo, hi, frac)` pair this sampler blends at `lod`; `hi == lo` when it samples one
/// level only (nearest mips, a magnified quad, or a LOD at the last level).
#[inline(always)]
fn mip_levels(lod: f32, mip: MipFilterMode, max: usize) -> (usize, usize, f32) {
    match mip {
        MipFilterMode::None => (0, 0, 0.0),
        MipFilterMode::Nearest => {
            let index = nearest_level(lod, max);
            (index, index, 0.0)
        }
        MipFilterMode::Linear if !lod.is_finite() || lod <= 0.0 => (0, 0, 0.0),
        MipFilterMode::Linear => {
            let l = lod.min(max as f32);
            let lo = (l.floor() as usize).min(max);
            (lo, (lo + 1).min(max), l - lo as f32)
        }
    }
}

/// Selects a level only when the existing sampler does not perform a mip blend.
#[inline(always)]
fn batch_level(lod: f32, mip: MipFilterMode, max: usize) -> Option<usize> {
    let (lo, hi, _) = mip_levels(lod, mip, max);
    if lo == hi {
        Some(lo)
    } else {
        None
    }
}

fn opaque_black() -> [Lane4; 4] {
    [
        Lane4::zero(),
        Lane4::zero(),
        Lane4::zero(),
        Lane4::splat_f32(1.0),
    ]
}

fn lanes_from(c: [[f32; 4]; 4]) -> [Lane4; 4] {
    [
        Lane4::from_f32s(c[0][0], c[0][1], c[0][2], c[0][3]),
        Lane4::from_f32s(c[1][0], c[1][1], c[1][2], c[1][3]),
        Lane4::from_f32s(c[2][0], c[2][1], c[2][2], c[2][3]),
        Lane4::from_f32s(c[3][0], c[3][1], c[3][2], c[3][3]),
    ]
}

/// Per-lane `max(du^2 + dv^2)` of the texel-space UV gradient of one 2x2 quad.
fn quad_rho(u: [f32; 4], v: [f32; 4], width: u32, height: u32) -> [f32; 4] {
    let w = width as f32;
    let h = height as f32;
    // Lane order matches `Lane4::dfdx` (`[TR-TL, TR-TL, BR-BL, BR-BL]`) and
    // `Lane4::dfdy` (`[TL-BL, TR-BR, TL-BL, TR-BR]`); squared magnitude ignores sign.
    let dux_top = (u[1] - u[0]) * w;
    let dux_bot = (u[3] - u[2]) * w;
    let dvx_top = (v[1] - v[0]) * h;
    let dvx_bot = (v[3] - v[2]) * h;
    let duy_left = (u[2] - u[0]) * w;
    let duy_right = (u[3] - u[1]) * w;
    let dvy_left = (v[2] - v[0]) * h;
    let dvy_right = (v[3] - v[1]) * h;
    let rho_x_top = dux_top * dux_top + dvx_top * dvx_top;
    let rho_x_bot = dux_bot * dux_bot + dvx_bot * dvx_bot;
    let rho_y_left = duy_left * duy_left + dvy_left * dvy_left;
    let rho_y_right = duy_right * duy_right + dvy_right * dvy_right;
    [
        rho_x_top.max(rho_y_left),
        rho_x_top.max(rho_y_right),
        rho_x_bot.max(rho_y_left),
        rho_x_bot.max(rho_y_right),
    ]
}

/// `0.5 * log2(max(du/dx^2 + dv/dx^2, du/dy^2 + dv/dy^2))` in texel units.
fn quad_lod(u: Lane4, v: Lane4, width: u32, height: u32) -> Lane4 {
    let rho = quad_rho(u.to_f32s(), v.to_f32s(), width, height);
    Lane4::from_f32s(rho[0], rho[1], rho[2], rho[3])
        .log2()
        .mul(Lane4::splat_f32(0.5))
}

/// Scalar port of the `Lane4::log2` polynomial (exponent extraction plus the same atanh
/// series) so `quad_lod_uniform` matches the vector lanes on positive finite rho without
/// a libm `log2f` call. It does not reproduce `Lane4::log2`'s IEEE results for zero,
/// negative, infinite or NaN input; callers pass a finite rho, and zero clamps to -126.
#[inline(always)]
fn fast_log2_f32(x: f32) -> f32 {
    // Positive floats sort by bit pattern, so the integer max clamps zero, negatives and
    // denormals to `MIN_POSITIVE`; this scalar copy has no `Lane4::log2` IEEE fixups.
    let bits = x.max(f32::MIN_POSITIVE).to_bits();
    let bits = bits.max(f32::MIN_POSITIVE.to_bits());
    let mut e = (bits >> 23) as i32 as f32 - 127.0;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    // Keep the mantissa in `[sqrt(0.5), sqrt(2)]` so the atanh series converges fast.
    let big = (m > core::f32::consts::SQRT_2) as u32 as f32;
    m *= 1.0 - 0.5 * big;
    e += big;
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let mut p = 1.0 / 7.0;
    p = p * t2 + 1.0 / 5.0;
    p = p * t2 + 1.0 / 3.0;
    p = p * t2 + 1.0;
    e + (2.0 * t) * p * core::f32::consts::LOG2_E
}

/// The two texel-space `rho` terms of one 2x2 quad, as `quad_lod_uniform` reduces them.
#[inline(always)]
fn quad_rho_terms(u: Lane4, v: Lane4, width: Lane4, height: Lane4) -> (Lane4, Lane4) {
    let dux = u.dfdx().mul(width);
    let duy = u.dfdy().mul(width);
    let dvx = v.dfdx().mul(height);
    let dvy = v.dfdy().mul(height);
    let rho_x = dux.mul(dux).add(dvx.mul(dvx));
    let rho_y = duy.mul(duy).add(dvy.mul(dvy));
    (rho_x, rho_y)
}

/// Largest texel-space `rho` of one 2x2 quad with pre-splatted axis sizes.
#[inline(always)]
fn quad_rho_sq_scaled(u: Lane4, v: Lane4, width: Lane4, height: Lane4) -> f32 {
    let (rho_x, rho_y) = quad_rho_terms(u, v, width, height);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Lanes 0/2 of `rho_x` and 0/1 of `rho_y` are the four rho terms.
        let terms = Lane4(i32x4_shuffle::<0, 2, 4, 5>(rho_x.0, rho_y.0));
        let pair = Lane4(i32x4_shuffle::<1, 0, 3, 2>(terms.0, terms.0));
        let m = terms.max(pair);
        let m2 = Lane4(i32x4_shuffle::<2, 3, 0, 1>(m.0, m.0));
        f32x4_extract_lane::<0>(m.max(m2).0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        // Lanes 0/2 of `rho_x` and 0/1 of `rho_y` are the four rho terms; the same
        // `f32::max` reduction keeps NaN handling identical to the scalar form.
        let rx = rho_x.to_f32s();
        let ry = rho_y.to_f32s();
        rx[0].max(rx[2]).max(ry[0]).max(ry[1])
    }
}

/// Largest texel-space `rho` of one 2x2 quad, the scalar reduction `quad_lod_uniform` uses.
#[inline(always)]
fn quad_rho_sq(u: Lane4, v: Lane4, width: u32, height: u32) -> f32 {
    quad_rho_sq_scaled(
        u,
        v,
        Lane4::splat_f32(width as f32),
        Lane4::splat_f32(height as f32),
    )
}

/// One LOD for the whole 2x2 quad: `0.5 * log2` of the largest texel-space rho in it.
#[inline(always)]
fn quad_lod_uniform(u: Lane4, v: Lane4, width: u32, height: u32) -> f32 {
    // One scalar log2 replaces the four vector lanes; `clamp_lod` bounds the result.
    fast_log2_f32(quad_rho_sq(u, v, width, height)) * 0.5
}

fn mip_dim(base: u32, level: u32) -> u32 {
    if base == 0 {
        0
    } else {
        (base >> level.min(31)).max(1)
    }
}

/// `floor(log2(max_dim)) + 1`: the most mip levels a `max_dim`-sized image may declare.
fn max_mip_levels(max_dim: u32) -> usize {
    if max_dim == 0 {
        return 1;
    }
    (u32::BITS - max_dim.leading_zeros()) as usize
}

fn zeroed_texels(width: u32, height: u32, is_float: bool) -> TexelData {
    zeroed_texels_depth(width, height, 1, is_float)
}

/// Levels with fewer texels stay in expanded `U8`/`F32` storage so the hot, L2-resident
/// samplers keep their zero-trap kernels and never pay a per-texel unpack branch.
const PACK_MIN_TEXELS: usize = 262_144;

/// Zeroed payload in the compact variant `format` packs into, matching `pack_decoded`.
fn zeroed_for_format(width: u32, height: u32, depth: u32, format: TexFormat) -> TexelData {
    let texels = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth.max(1) as usize);
    if format.is_depth() {
        return TexelData::Depth(vec![0.0; texels]);
    }
    if format == TexFormat::Rgba16F {
        return TexelData::F16(vec![0; texels * 4]);
    }
    if format.is_float() || format.is_integer() {
        return TexelData::F32(vec![0.0; texels * 4]);
    }
    if texels >= PACK_MIN_TEXELS {
        match format {
            TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => {
                return TexelData::R8(vec![0; texels]);
            }
            TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => {
                return TexelData::Rg8(vec![0; texels * 2]);
            }
            TexFormat::Rgb8 | TexFormat::Srgb8 => {
                return TexelData::Rgb8(vec![0; texels * 3 + 1]);
            }
            _ => {}
        }
    }
    TexelData::U8(vec![0; texels * 4])
}

/// Stored bytes one level of `format` holds, matching `zeroed_for_format` and `pack_decoded`.
fn stored_level_bytes(format: TexFormat, texels: usize) -> usize {
    if format.is_depth() {
        return texels.saturating_mul(4);
    }
    if format == TexFormat::Rgba16F {
        return texels.saturating_mul(8);
    }
    if format.is_float() || format.is_integer() {
        return texels.saturating_mul(16);
    }
    if texels >= PACK_MIN_TEXELS {
        match format {
            TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => return texels,
            TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => return texels.saturating_mul(2),
            TexFormat::Rgb8 | TexFormat::Srgb8 => {
                return texels.saturating_mul(3).saturating_add(1);
            }
            _ => {}
        }
    }
    texels.saturating_mul(4)
}

/// Packs one large opaque diffuse level to RGB565, or `None` when it stays expanded.
#[inline(never)]
fn pack_rgb565_level(level: &MipLevel) -> Option<Vec<u16>> {
    match &level.data {
        TexelData::U8(d) if all_opaque(d) && !is_likely_normal_map(d) => {
            let mut out = Vec::with_capacity(d.len() / 4);
            for px in d.chunks_exact(4) {
                out.push(pack565(px[0], px[1], px[2]));
            }
            Some(out)
        }
        TexelData::Rgb8(d) if !is_likely_normal_map_rgb8(d) => {
            let mut out = Vec::with_capacity(d.len() / 3);
            for px in d.chunks_exact(3) {
                out.push(pack565(px[0], px[1], px[2]));
            }
            Some(out)
        }
        _ => None,
    }
}

/// True when every texel of `bytes` has `alpha == 255`.
fn all_opaque(bytes: &[u8]) -> bool {
    bytes.chunks_exact(4).all(|px| px[3] == 255)
}

/// Packs a decoded RGBA payload into the compact variant its format keeps. Only applies when
/// the decoded channels already match the variant, so every read expands bit-exactly.
fn pack_decoded(
    data: TexelData,
    format: TexFormat,
    width: u32,
    height: u32,
    depth: u32,
) -> TexelData {
    let texels = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth.max(1) as usize);
    if texels == 0 {
        return data;
    }
    if format.is_depth() {
        let TexelData::F32(d) = &data else {
            return data;
        };
        if d.len() < texels * 4
            || !d
                .chunks_exact(4)
                .all(|px| px[0] == px[1] && px[0] == px[2] && px[3] == 1.0)
        {
            return data;
        }
        return TexelData::Depth(d.chunks_exact(4).map(|px| px[0]).collect());
    }
    if texels < PACK_MIN_TEXELS {
        return data;
    }
    let TexelData::U8(d) = &data else { return data };
    match format {
        TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => {
            let packed = match format {
                TexFormat::Alpha8 => d
                    .chunks_exact(4)
                    .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0),
                TexFormat::Luminance8 => d
                    .chunks_exact(4)
                    .all(|px| px[0] == px[1] && px[0] == px[2] && px[3] == 255),
                _ => d
                    .chunks_exact(4)
                    .all(|px| px[1] == 0 && px[2] == 0 && px[3] == 255),
            };
            if !packed {
                return data;
            }
            let channel = if format == TexFormat::Alpha8 { 3 } else { 0 };
            TexelData::R8(d.chunks_exact(4).map(|px| px[channel]).collect())
        }
        TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => {
            let packed = if format == TexFormat::LuminanceAlpha8 {
                d.chunks_exact(4).all(|px| px[0] == px[1] && px[0] == px[2])
            } else {
                d.chunks_exact(4).all(|px| px[2] == 0 && px[3] == 255)
            };
            if !packed {
                return data;
            }
            let mut out = Vec::with_capacity(texels * 2);
            let luminance_alpha = format == TexFormat::LuminanceAlpha8;
            for px in d.chunks_exact(4) {
                if luminance_alpha {
                    out.extend_from_slice(&[px[0], px[3]]);
                } else {
                    out.extend_from_slice(&[px[0], px[1]]);
                }
            }
            TexelData::Rg8(out)
        }
        TexFormat::Rgb8 | TexFormat::Srgb8 | TexFormat::Rgba8 | TexFormat::Srgb8Alpha8 => {
            // An `Rgb8` source expands alpha to 255; an RGBA source must be verified opaque.
            if !all_opaque(d) {
                return data;
            }
            let mut out = Vec::with_capacity(texels * 3 + 1);
            for px in d.chunks_exact(4) {
                out.extend_from_slice(&px[..3]);
            }
            out.push(0);
            TexelData::Rgb8(out)
        }
        _ => data,
    }
}

/// Zeroed RGBA storage for `depth` images of `width x height`.
fn zeroed_texels_depth(width: u32, height: u32, depth: u32, is_float: bool) -> TexelData {
    let count = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth.max(1) as usize)
        .saturating_mul(4);
    if is_float {
        TexelData::F32(vec![0.0; count])
    } else {
        TexelData::U8(vec![0; count])
    }
}

/// Reserves the slots below `level` as empty levels: a `texImage2D` at level > 0 leaves every
/// lower level undefined, so the chain stays incomplete and allocates no texel bytes.
fn ensure_levels(levels: &mut Vec<MipLevel>, level: usize) {
    while levels.len() < level {
        levels.push(MipLevel::empty());
    }
}

fn aligned_stride(row_bytes: usize, alignment: usize) -> usize {
    let a = alignment.max(1);
    row_bytes.div_ceil(a) * a
}

/// Reciprocal of the 8-bit texel range, shared by every U8 normalization site.
const INV_255: f32 = 1.0 / 255.0;

/// Reciprocal of the fixed-point bilinear scale: one texel step is `256 * 256` units.
const INV_255_65536: f32 = 1.0 / (255.0 * 65536.0);

/// Exact IEEE sRGB-to-linear decode for every 8-bit code, indexed by the raw byte.
#[rustfmt::skip]
#[allow(clippy::excessive_precision)]
const SRGB_TO_LINEAR: [f32; 256] = [
    0f32, 0.000303526984f32, 0.000607053967f32, 0.000910580951f32,
    0.00121410793f32, 0.00151763492f32, 0.0018211619f32, 0.00212468888f32,
    0.00242821587f32, 0.00273174285f32, 0.00303526984f32, 0.00334653576f32,
    0.00367650732f32, 0.00402471702f32, 0.00439144204f32, 0.00477695348f32,
    0.0051815167f32, 0.00560539162f32, 0.00604883302f32, 0.00651209079f32,
    0.00699541019f32, 0.00749903204f32, 0.00802319299f32, 0.00856812562f32,
    0.0091340587f32, 0.00972121732f32, 0.010329823f32, 0.010960094f32,
    0.0116122452f32, 0.0122864884f32, 0.0129830323f32, 0.013702083f32,
    0.0144438436f32, 0.0152085144f32, 0.0159962934f32, 0.0168073758f32,
    0.0176419545f32, 0.0185002201f32, 0.019382361f32, 0.0202885631f32,
    0.0212190104f32, 0.0221738848f32, 0.0231533662f32, 0.0241576324f32,
    0.0251868596f32, 0.0262412219f32, 0.0273208916f32, 0.0284260395f32,
    0.0295568344f32, 0.0307134437f32, 0.0318960331f32, 0.0331047666f32,
    0.0343398068f32, 0.0356013149f32, 0.0368894504f32, 0.0382043716f32,
    0.0395462353f32, 0.0409151969f32, 0.0423114106f32, 0.0437350293f32,
    0.0451862044f32, 0.0466650863f32, 0.0481718242f32, 0.049706566f32,
    0.0512694584f32, 0.052860647f32, 0.0544802764f32, 0.05612849f32,
    0.0578054302f32, 0.0595112382f32, 0.0612460542f32, 0.0630100177f32,
    0.0648032667f32, 0.0666259386f32, 0.0684781698f32, 0.0703600957f32,
    0.0722718507f32, 0.0742135684f32, 0.0761853815f32, 0.0781874218f32,
    0.0802198203f32, 0.0822827071f32, 0.0843762115f32, 0.086500462f32,
    0.0886555863f32, 0.0908417112f32, 0.0930589628f32, 0.0953074666f32,
    0.0975873471f32, 0.0998987282f32, 0.102241733f32, 0.104616484f32,
    0.107023103f32, 0.109461711f32, 0.111932428f32, 0.114435374f32,
    0.116970668f32, 0.119538428f32, 0.122138772f32, 0.124771818f32,
    0.12743768f32, 0.130136477f32, 0.132868322f32, 0.13563333f32,
    0.138431615f32, 0.141263291f32, 0.144128471f32, 0.147027266f32,
    0.14995979f32, 0.152926152f32, 0.155926464f32, 0.158960835f32,
    0.162029376f32, 0.165132195f32, 0.1682694f32, 0.171441101f32,
    0.174647404f32, 0.177888416f32, 0.181164244f32, 0.184474995f32,
    0.187820772f32, 0.191201683f32, 0.19461783f32, 0.19806932f32,
    0.201556254f32, 0.205078736f32, 0.20863687f32, 0.212230757f32,
    0.2158605f32, 0.2195262f32, 0.223227957f32, 0.226965874f32,
    0.230740049f32, 0.234550582f32, 0.238397574f32, 0.242281122f32,
    0.246201327f32, 0.250158285f32, 0.254152094f32, 0.258182853f32,
    0.262250658f32, 0.266355605f32, 0.270497791f32, 0.274677312f32,
    0.278894263f32, 0.28314874f32, 0.287440838f32, 0.29177065f32,
    0.296138271f32, 0.300543794f32, 0.304987314f32, 0.309468923f32,
    0.313988713f32, 0.318546778f32, 0.323143209f32, 0.327778098f32,
    0.332451536f32, 0.337163615f32, 0.341914425f32, 0.346704056f32,
    0.3515326f32, 0.356400144f32, 0.36130678f32, 0.366252596f32,
    0.37123768f32, 0.376262123f32, 0.381326011f32, 0.386429434f32,
    0.391572478f32, 0.396755231f32, 0.40197778f32, 0.407240212f32,
    0.412542613f32, 0.417885071f32, 0.42326767f32, 0.428690497f32,
    0.434153636f32, 0.439657174f32, 0.445201195f32, 0.450785783f32,
    0.456411023f32, 0.462077f32, 0.467783796f32, 0.473531496f32,
    0.479320183f32, 0.48514994f32, 0.49102085f32, 0.496932995f32,
    0.502886458f32, 0.508881321f32, 0.514917665f32, 0.520995573f32,
    0.527115126f32, 0.533276404f32, 0.539479489f32, 0.545724461f32,
    0.552011402f32, 0.55834039f32, 0.564711506f32, 0.571124829f32,
    0.57758044f32, 0.584078418f32, 0.590618841f32, 0.597201788f32,
    0.603827339f32, 0.610495571f32, 0.617206562f32, 0.623960392f32,
    0.630757136f32, 0.637596874f32, 0.644479682f32, 0.651405637f32,
    0.658374817f32, 0.665387298f32, 0.672443157f32, 0.67954247f32,
    0.686685312f32, 0.693871761f32, 0.701101892f32, 0.70837578f32,
    0.715693501f32, 0.723055129f32, 0.73046074f32, 0.737910409f32,
    0.74540421f32, 0.752942217f32, 0.760524505f32, 0.768151147f32,
    0.775822218f32, 0.783537792f32, 0.79129794f32, 0.799102738f32,
    0.806952258f32, 0.814846572f32, 0.822785754f32, 0.830769877f32,
    0.838799012f32, 0.846873232f32, 0.854992608f32, 0.863157213f32,
    0.871367119f32, 0.879622397f32, 0.887923118f32, 0.896269353f32,
    0.904661174f32, 0.913098652f32, 0.921581856f32, 0.930110858f32,
    0.938685728f32, 0.947306537f32, 0.955973353f32, 0.964686248f32,
    0.97344529f32, 0.98225055f32, 0.991102097f32, 1f32,
];

/// Round-half-away-from-zero for non-negative finite values, matching `f32::round` without
/// the `roundf` call; values at or below zero round to zero.
#[inline(always)]
fn round_nonneg(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let t = x.trunc();
    t + if x - t >= 0.5 { 1.0 } else { 0.0 }
}

/// Quantizes one filtered channel to the nearest sRGB code and decodes it through the LUT.
/// The clamp bounds the product to `0..=255` (NaN stays NaN), so the signed cast is exact
/// and costs the 6-op `fptosi` rather than the 13-op unsigned `fptoui` on wasm.
#[inline(always)]
fn srgb_channel(c: f32) -> f32 {
    let code = round_nonneg(c.clamp(0.0, 1.0) * 255.0) as i32;
    SRGB_TO_LINEAR[code.clamp(0, 255) as usize]
}

/// Decodes the RGB channels of a sampled sRGB texel; alpha stays linear.
fn srgb_rgba(c: [f32; 4]) -> [f32; 4] {
    [
        srgb_channel(c[0]),
        srgb_channel(c[1]),
        srgb_channel(c[2]),
        c[3],
    ]
}

/// Decodes one RGBA8 sRGB texel to linear RGBA lanes: RGB through the LUT, alpha linear.
#[inline(always)]
fn srgb_u8_to_lane4(px: [u8; 4]) -> Lane4 {
    Lane4::from_f32s(
        SRGB_TO_LINEAR[px[0] as usize],
        SRGB_TO_LINEAR[px[1] as usize],
        SRGB_TO_LINEAR[px[2] as usize],
        px[3] as f32 * INV_255,
    )
}

fn to_u8(v: f32) -> u8 {
    round_nonneg(v.clamp(0.0, 1.0) * 255.0) as u8
}

fn from_u8(b: u8) -> f32 {
    b as f32 * INV_255
}

/// RGB565 pack: five red bits, six green, five blue, rounded to nearest.
fn pack565(r: u8, g: u8, b: u8) -> u16 {
    let r5 = (r as u32 * 31 + 127) / 255;
    let g6 = (g as u32 * 63 + 127) / 255;
    let b5 = (b as u32 * 31 + 127) / 255;
    ((r5 << 11) | (g6 << 5) | b5) as u16
}

/// Expands a 565 field to 8 bits by bit replication, the usual hardware behaviour.
fn expand565_r(v: u16) -> u8 {
    let r = ((v >> 11) & 0x1f) as u8;
    (r << 3) | (r >> 2)
}

fn expand565_g(v: u16) -> u8 {
    let g = ((v >> 5) & 0x3f) as u8;
    (g << 2) | (g >> 4)
}

fn expand565_b(v: u16) -> u8 {
    let b = (v & 0x1f) as u8;
    (b << 3) | (b >> 2)
}

/// True when a tangent-space normal map's blue channel dominates: at least 92% of sampled
/// pixels have `b >= 128` and the mean blue is at least 195. Packing one to RGB565 would
/// colour the dimple rims, so the caller keeps it lossless instead.
fn is_likely_normal_map(rgba: &[u8]) -> bool {
    normal_map_stats(rgba.chunks_exact(4).map(|px| (px[0], px[1], px[2])))
}

/// `is_likely_normal_map` for an opaque `Rgb8` payload with no alpha byte.
fn is_likely_normal_map_rgb8(rgb: &[u8]) -> bool {
    normal_map_stats(rgb.chunks_exact(3).map(|px| (px[0], px[1], px[2])))
}

/// Shared blue-dominance test over every 16th pixel, so a 4K normal map is cheap to judge.
fn normal_map_stats(pixels: impl Iterator<Item = (u8, u8, u8)>) -> bool {
    let (mut sampled, mut blue_high, mut blue_sum) = (0usize, 0usize, 0u64);
    for (i, (_, _, b)) in pixels.enumerate() {
        if i % 16 != 0 {
            continue;
        }
        sampled += 1;
        if b >= 128 {
            blue_high += 1;
        }
        blue_sum += u64::from(b);
    }
    if sampled == 0 {
        return false;
    }
    let high_ratio = blue_high * 100 >= sampled * 92;
    let mean_blue = blue_sum / sampled as u64;
    high_ratio && mean_blue >= 195
}

/// Encodes one top-down RGBA plane into an existing bottom-up F16 level in place.
#[inline(never)]
fn encode_f16_flipped(dst: &mut [u16], rgba: &[f32], w: usize, h: usize) {
    let row_floats = w * 4;
    if row_floats == 0 || h == 0 {
        return;
    }
    let count = row_floats * h;
    let src = &rgba[..count];
    let dst = &mut dst[..count];
    for (dst_row, src_row) in dst
        .chunks_exact_mut(row_floats)
        .zip(src.chunks_exact(row_floats).rev())
    {
        encode_f16_row(dst_row, src_row);
    }
}

/// Cold fallback for a row block with a subnormal, overflow, infinity or NaN lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
fn encode_f16_row_slow_block(dst: &mut [u16], src: &[f32]) {
    for (out_chunk, in_chunk) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let h4 = f32_to_f16_x4([in_chunk[0], in_chunk[1], in_chunk[2], in_chunk[3]]);
        out_chunk.copy_from_slice(&h4);
    }
}

/// Encodes one RGBA row into half floats, four pixels per step on wasm32 SIMD128.
#[inline(always)]
fn encode_f16_row(dst: &mut [u16], src: &[f32]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let mut src_chunks = src.chunks_exact(16);
        let mut dst_chunks = dst.chunks_exact_mut(16);
        let zero = i32x4_splat(0);
        let abs_mask = i32x4_splat(0x7fff_ffff);
        for (out_chunk, in_chunk) in dst_chunks.by_ref().zip(src_chunks.by_ref()) {
            let p0 = f32x4(in_chunk[0], in_chunk[1], in_chunk[2], in_chunk[3]);
            let a0 = v128_and(p0, abs_mask);
            let n0 = f16_fast_normal_mask(a0);
            let mut valid = v128_or(n0, i32x4_eq(a0, zero));
            let h0 = f32_bits_to_f16_fast_lanes(p0, a0, n0);
            let p1 = f32x4(in_chunk[4], in_chunk[5], in_chunk[6], in_chunk[7]);
            let a1 = v128_and(p1, abs_mask);
            let n1 = f16_fast_normal_mask(a1);
            valid = v128_and(valid, v128_or(n1, i32x4_eq(a1, zero)));
            let h1 = f32_bits_to_f16_fast_lanes(p1, a1, n1);
            let p2 = f32x4(in_chunk[8], in_chunk[9], in_chunk[10], in_chunk[11]);
            let a2 = v128_and(p2, abs_mask);
            let n2 = f16_fast_normal_mask(a2);
            valid = v128_and(valid, v128_or(n2, i32x4_eq(a2, zero)));
            let h2 = f32_bits_to_f16_fast_lanes(p2, a2, n2);
            let p3 = f32x4(in_chunk[12], in_chunk[13], in_chunk[14], in_chunk[15]);
            let a3 = v128_and(p3, abs_mask);
            let n3 = f16_fast_normal_mask(a3);
            valid = v128_and(valid, v128_or(n3, i32x4_eq(a3, zero)));
            let h3 = f32_bits_to_f16_fast_lanes(p3, a3, n3);
            if i8x16_bitmask(valid) == 0xffff {
                let (lo_dst, hi_dst) = out_chunk.split_at_mut(8);
                store_u16x8(lo_dst, u16x8_narrow_i32x4(h0, h1));
                store_u16x8(hi_dst, u16x8_narrow_i32x4(h2, h3));
            } else {
                encode_f16_row_slow_block(out_chunk, in_chunk);
            }
        }
        let rem_src = src_chunks.remainder();
        let rem_dst = dst_chunks.into_remainder();
        if !rem_src.is_empty() {
            encode_f16_row_slow_block(rem_dst, rem_src);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for (out_chunk, in_chunk) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            let h4 = f32_to_f16_x4([in_chunk[0], in_chunk[1], in_chunk[2], in_chunk[3]]);
            out_chunk.copy_from_slice(&h4);
        }
    }
}

/// Decodes a 16-bit IEEE-754 half float into `f32`.
pub(crate) fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x03ff) as u32;
    match exp {
        0 if mant == 0 => 0.0 * sign,
        0 => sign * (mant as f32) * (1.0 / 16_777_216.0),
        0x1f if mant == 0 => sign * f32::INFINITY,
        0x1f => f32::NAN,
        _ => sign * f32::from_bits(((exp + 127 - 15) << 23) | (mant << 13)),
    }
}

/// Encodes an `f32` as IEEE-754 binary16 with round-to-nearest-even, preserving signed zero,
/// subnormals, infinities and NaN; out-of-range values become infinity.
pub(crate) fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        let nan = if mant != 0 { 0x0200 } else { 0 };
        return sign | 0x7c00 | nan;
    }
    let rebias = exp - 112;
    if rebias >= 0x1f {
        return sign | 0x7c00;
    }
    if rebias <= 0 {
        if rebias < -10 {
            return sign;
        }
        let shift = (14 - rebias) as u32;
        let m = mant | 0x0080_0000;
        let rounded = m + (1 << (shift - 1)) - 1 + ((m >> shift) & 1);
        return sign | ((rounded >> shift) as u16);
    }
    let rounded = mant + 0x0fff + ((mant >> 13) & 1);
    let mut half_exp = rebias as u32;
    let half_mant = rounded >> 13;
    if half_mant == 0x400 {
        half_exp += 1;
        if half_exp >= 0x1f {
            return sign | 0x7c00;
        }
        return sign | ((half_exp as u16) << 10);
    }
    sign | ((half_exp as u16) << 10) | half_mant as u16
}

/// Slow half-float decode for subnormals, infinity and NaN, from u16-extended lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16_to_f32_x4_bits_slow(raw: v128) -> v128 {
    let sign = i32x4_shl(v128_and(raw, i32x4_splat(0x8000)), 16);
    let abs = v128_and(raw, i32x4_splat(0x7fff));
    let exp = u32x4_shr(abs, 10);
    let mant = v128_and(raw, i32x4_splat(0x03ff));
    let normal = v128_or(
        sign,
        i32x4_add(i32x4_shl(abs, 13), i32x4_splat(0x3800_0000)),
    );
    let sub_scale = f32x4_splat(1.0 / 16_777_216.0);
    let sub = v128_or(sign, f32x4_mul(f32x4_convert_i32x4(mant), sub_scale));
    let inf = v128_or(sign, i32x4_splat(0x7f80_0000));
    let special = lane_select_i32(
        inf,
        i32x4_splat(0x7fc0_0000),
        i32x4_eq(mant, i32x4_splat(0)),
    );
    let low = lane_select_i32(sub, normal, i32x4_eq(exp, i32x4_splat(0)));
    lane_select_i32(special, low, i32x4_eq(exp, i32x4_splat(31)))
}

/// Decodes four packed half-float channels in a v128; returns the f32 lane bits.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16_to_f32_x4_bits(raw: v128) -> v128 {
    let raw = u32x4_extend_low_u16x8(raw);
    let abs = v128_and(raw, i32x4_splat(0x7fff));
    let exp = u32x4_shr(abs, 10);
    let zero = i32x4_splat(0);
    let is_zero = i32x4_eq(abs, zero);
    let valid = v128_or(
        v128_and(i32x4_ne(exp, zero), i32x4_lt(exp, i32x4_splat(31))),
        is_zero,
    );
    if i8x16_bitmask(valid) == 0xffff {
        let sign = i32x4_shl(v128_and(raw, i32x4_splat(0x8000)), 16);
        let normal = v128_or(
            sign,
            i32x4_add(i32x4_shl(abs, 13), i32x4_splat(0x3800_0000)),
        );
        lane_select_i32(sign, normal, is_zero)
    } else {
        f16_to_f32_x4_bits_slow(raw)
    }
}

/// Fast RGBA16F texel decode that ANDs the per-lane normal-or-zero mask into `acc`.
/// Callers check `acc` once for the whole quad, so each texel has no validity branch.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16_plain_texel(h: [u16; 4], acc: v128) -> (Lane4, v128) {
    let raw = i64x2(
        (u64::from(h[0])
            | (u64::from(h[1]) << 16)
            | (u64::from(h[2]) << 32)
            | (u64::from(h[3]) << 48)) as i64,
        0,
    );
    let zero16 = i32x4_splat(0);
    let abs16 = v128_and(raw, i32x4_splat(0x7fff_7fff));
    let is_zero16 = i16x8_eq(abs16, zero16);
    let exp16 = u16x8_shr(abs16, 10);
    let valid16 = v128_or(
        v128_and(
            i16x8_ne(exp16, zero16),
            i16x8_ne(exp16, i32x4_splat(0x001f_001f)),
        ),
        is_zero16,
    );
    let acc = v128_and(acc, valid16);
    let abs32 = u32x4_extend_low_u16x8(abs16);
    let sign = v128_and(i32x4_extend_low_i16x8(raw), i32x4_splat(i32::MIN));
    let normal = v128_or(
        sign,
        i32x4_add(i32x4_shl(abs32, 13), i32x4_splat(0x3800_0000)),
    );
    let zero32 = i32x4_extend_low_i16x8(is_zero16);
    (Lane4(lane_select_i32(sign, normal, zero32)), acc)
}

/// Fast RGBA16F texel at an index whose slice bound is proven by the caller.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16_plain_texel_at(pixels: &[[u16; 4]], index: usize, last: usize, acc: v128) -> (Lane4, v128) {
    f16_plain_texel(pixels[index.min(last)], acc)
}

/// Decodes four half-float channels to f32 lanes; bit-identical to `f16_to_f32`.
#[inline(always)]
fn f16_to_f32_x4(h: [u16; 4]) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let raw = u64::from(h[0])
            | (u64::from(h[1]) << 16)
            | (u64::from(h[2]) << 32)
            | (u64::from(h[3]) << 48);
        Lane4(f16_to_f32_x4_bits(i64x2(raw as i64, 0)))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::from_bits(h.map(f16_to_f32_bits))
    }
}

/// Branchless scalar mirror of the SIMD half-to-float bit mapping.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn f16_to_f32_bits(h: u16) -> u32 {
    let raw = u32::from(h);
    let sign = (raw & 0x8000) << 16;
    let abs = raw & 0x7fff;
    let exp = abs >> 10;
    let mant = raw & 0x03ff;
    let normal = sign | ((abs << 13) + 0x3800_0000);
    let sub = sign | ((mant as f32) * (1.0 / 16_777_216.0)).to_bits();
    let special = if mant == 0 {
        sign | 0x7f80_0000
    } else {
        0x7fc0_0000
    };
    if exp == 31 {
        special
    } else if exp == 0 {
        sub
    } else {
        normal
    }
}

/// Lowest normal finite f32 magnitude that converts without subnormal work.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const F16_FAST_MIN: f32 = f32::from_bits(0x3880_0000);

/// First f32 magnitude whose half value rounds to infinity; at or above takes the slow path.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const F16_FAST_MAX: f32 = f32::from_bits(0x477f_f000);

/// `0x0fff - 0x3800_0000`: folds exponent rebias and the round-to-nearest-even bias into one add.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const F16_FAST_ROUND_BIAS: i32 = 0x0fff - 0x3800_0000;

/// Lane mask of `|bits|` values that are normal finite and cannot overflow to infinity.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16_fast_normal_mask(abs: v128) -> v128 {
    v128_and(
        f32x4_ge(abs, f32x4_splat(F16_FAST_MIN)),
        f32x4_lt(abs, f32x4_splat(F16_FAST_MAX)),
    )
}

/// Converts normal-or-zero lanes to half bits; zero lanes keep only their sign bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f32_bits_to_f16_fast_lanes(bits: v128, abs: v128, normal: v128) -> v128 {
    let sign = i32x4_shl(u32x4_shr(bits, 31), 15);
    let round_bit = u32x4_shr(i32x4_shl(abs, 18), 31);
    let rounded = i32x4_add(i32x4_add(abs, i32x4_splat(F16_FAST_ROUND_BIAS)), round_bit);
    v128_or(sign, v128_and(u32x4_shr(rounded, 13), normal))
}

/// Cold exact branchless conversion for a quad with a subnormal, overflow, infinity or NaN lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(always)]
fn f32_bits_to_f16_x4_slow(bits: v128) -> v128 {
    let sign = v128_and(u32x4_shr(bits, 16), i32x4_splat(0x8000));
    let exp = v128_and(u32x4_shr(bits, 23), i32x4_splat(0xff));
    let mant = v128_and(bits, i32x4_splat(0x007f_ffff));
    let rebias = i32x4_sub(exp, i32x4_splat(112));
    let rounded = i32x4_add(
        i32x4_add(mant, i32x4_splat(0x0fff)),
        v128_and(u32x4_shr(mant, 13), i32x4_splat(1)),
    );
    let half_mant = u32x4_shr(rounded, 13);
    let carry = v128_and(u32x4_shr(half_mant, 10), i32x4_splat(1));
    let half_exp = i32x4_add(rebias, carry);
    let normal_raw = v128_or(
        v128_or(sign, i32x4_shl(half_exp, 10)),
        v128_and(half_mant, i32x4_splat(0x03ff)),
    );
    let normal = lane_select_i32(
        normal_raw,
        v128_or(sign, i32x4_splat(0x7c00)),
        i32x4_lt(half_exp, i32x4_splat(0x1f)),
    );
    let abs_bits = v128_and(bits, i32x4_splat(0x7fff_ffff));
    let scaled = f32x4_mul(abs_bits, f32x4_splat(16_777_216.0));
    let sub = v128_or(
        sign,
        crate::math::trunc_i32_bounded_v128(f32x4_nearest(scaled)),
    );
    let special = v128_or(
        sign,
        v128_or(
            i32x4_splat(0x7c00),
            v128_and(i32x4_ne(mant, i32x4_splat(0)), i32x4_splat(0x0200)),
        ),
    );
    let low = lane_select_i32(sub, normal, i32x4_lt(exp, i32x4_splat(113)));
    lane_select_i32(special, low, i32x4_eq(exp, i32x4_splat(255)))
}

/// Encodes four packed f32 lanes as half bits; bit-identical to `f32_to_f16`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f32_bits_to_f16_x4(bits: v128) -> v128 {
    let abs = v128_and(bits, i32x4_splat(0x7fff_ffff));
    let normal = f16_fast_normal_mask(abs);
    let valid = v128_or(normal, i32x4_eq(abs, i32x4_splat(0)));
    if i8x16_bitmask(valid) == 0xffff {
        f32_bits_to_f16_fast_lanes(bits, abs, normal)
    } else {
        f32_bits_to_f16_x4_slow(bits)
    }
}

/// Stores eight packed half-float lanes to a 16-byte output slice.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn store_u16x8(out: &mut [u16], packed: v128) {
    let lo = i64x2_extract_lane::<0>(packed) as u64;
    let hi = i64x2_extract_lane::<1>(packed) as u64;
    let halves = [
        lo as u16,
        (lo >> 16) as u16,
        (lo >> 32) as u16,
        (lo >> 48) as u16,
        hi as u16,
        (hi >> 16) as u16,
        (hi >> 32) as u16,
        (hi >> 48) as u16,
    ];
    out.copy_from_slice(&halves);
}

/// Encodes four f32 lanes as half floats; bit-identical to `f32_to_f16`.
#[inline(always)]
fn f32_to_f16_x4(v: [f32; 4]) -> [u16; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let bits = f32x4(v[0], v[1], v[2], v[3]);
        let res = f32_bits_to_f16_x4(bits);
        let packed = u16x8_narrow_i32x4(res, res);
        let lo = i64x2_extract_lane::<0>(packed) as u64;
        [
            lo as u16,
            (lo >> 16) as u16,
            (lo >> 32) as u16,
            (lo >> 48) as u16,
        ]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        v.map(|x| f32_to_f16_bits(x.to_bits()))
    }
}

/// Branchless scalar mirror of the SIMD float-to-half bit mapping.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn f32_to_f16_bits(bits: u32) -> u16 {
    let sign = (bits >> 16) & 0x8000;
    let exp = (bits >> 23) & 0xff;
    let mant = bits & 0x007f_ffff;
    let rebias = exp as i32 - 112;
    let rounded = mant + 0x0fff + ((mant >> 13) & 1);
    let half_mant = rounded >> 13;
    let carry = (half_mant >> 10) & 1;
    let half_exp = rebias + carry as i32;
    let normal_raw = sign | ((half_exp as u32) << 10) | (half_mant & 0x03ff);
    let normal = if half_exp < 0x1f {
        normal_raw
    } else {
        sign | 0x7c00
    };
    let scaled = f32::from_bits(bits & 0x7fff_ffff) * 16_777_216.0;
    let sub = sign | (scaled.round_ties_even() as i32 as u32);
    let special = sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 };
    if exp == 255 {
        special as u16
    } else if exp < 113 {
        sub as u16
    } else {
        normal as u16
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    let lo = bytes.get(offset).copied().unwrap_or(0) as u16;
    let hi = bytes.get(offset + 1).copied().unwrap_or(0) as u16;
    lo | (hi << 8)
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    let b0 = bytes.get(offset).copied().unwrap_or(0) as u32;
    let b1 = bytes.get(offset + 1).copied().unwrap_or(0) as u32;
    let b2 = bytes.get(offset + 2).copied().unwrap_or(0) as u32;
    let b3 = bytes.get(offset + 3).copied().unwrap_or(0) as u32;
    b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
}

/// Client pixel format (`GL_RED`, `GL_RG`, `GL_DEPTH_STENCIL`, ...), which owns channel count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SrcFormat {
    Red,
    Rg,
    Rgb,
    Rgba,
    Alpha,
    Luminance,
    LuminanceAlpha,
    Depth,
    DepthStencil,
    RedInteger,
    RgInteger,
    RgbInteger,
    RgbaInteger,
}

impl SrcFormat {
    fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x1903 => Some(Self::Red),
            0x8227 => Some(Self::Rg),
            0x1907 => Some(Self::Rgb),
            0x1908 => Some(Self::Rgba),
            0x1906 => Some(Self::Alpha),
            0x1909 => Some(Self::Luminance),
            0x190A => Some(Self::LuminanceAlpha),
            0x1902 => Some(Self::Depth),
            0x84F9 => Some(Self::DepthStencil),
            0x8D94 => Some(Self::RedInteger),
            0x8228 => Some(Self::RgInteger),
            0x8D98 => Some(Self::RgbInteger),
            0x8D99 => Some(Self::RgbaInteger),
            _ => None,
        }
    }

    fn channels(self) -> usize {
        match self {
            Self::Red
            | Self::Alpha
            | Self::Luminance
            | Self::Depth
            | Self::DepthStencil
            | Self::RedInteger => 1,
            Self::Rg | Self::LuminanceAlpha | Self::RgInteger => 2,
            Self::Rgb | Self::RgbInteger => 3,
            Self::Rgba | Self::RgbaInteger => 4,
        }
    }

    fn is_integer(self) -> bool {
        matches!(
            self,
            Self::RedInteger | Self::RgInteger | Self::RgbInteger | Self::RgbaInteger
        )
    }

    fn is_depth(self) -> bool {
        matches!(self, Self::Depth | Self::DepthStencil)
    }

    /// GLES 3.0 §3.8.3 channel expansion for a source with fewer than four components.
    fn expand(self, c: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Red | Self::RedInteger => [c[0], 0.0, 0.0, 1.0],
            Self::Rg | Self::RgInteger => [c[0], c[1], 0.0, 1.0],
            Self::Rgb | Self::RgbInteger => [c[0], c[1], c[2], 1.0],
            Self::Rgba | Self::RgbaInteger => c,
            Self::Alpha => [0.0, 0.0, 0.0, c[0]],
            Self::Luminance => [c[0], c[0], c[0], 1.0],
            Self::LuminanceAlpha => [c[0], c[0], c[0], c[1]],
            Self::Depth | Self::DepthStencil => [c[0], c[0], c[0], 1.0],
        }
    }
}

fn type_layout(comps: usize, ty: TexDataType) -> (usize, usize, bool) {
    match ty {
        TexDataType::UnsignedByte | TexDataType::Byte => (comps, 1, false),
        TexDataType::UnsignedShort | TexDataType::Short | TexDataType::HalfFloat => {
            (comps, 2, false)
        }
        TexDataType::Float
        | TexDataType::UnsignedInt
        | TexDataType::Int
        | TexDataType::UnsignedInt248 => (comps, 4, false),
        TexDataType::UnsignedShort565
        | TexDataType::UnsignedShort4444
        | TexDataType::UnsignedShort5551 => (1, 2, true),
    }
}

fn packed_rgba(ty: TexDataType, v: u16) -> [f32; 4] {
    match ty {
        TexDataType::UnsignedShort565 => {
            let r = (v >> 11) & 0x1f;
            let g = (v >> 5) & 0x3f;
            let b = v & 0x1f;
            [r as f32 / 31.0, g as f32 / 63.0, b as f32 / 31.0, 1.0]
        }
        TexDataType::UnsignedShort4444 => {
            let r = (v >> 12) & 0xf;
            let g = (v >> 8) & 0xf;
            let b = (v >> 4) & 0xf;
            let a = v & 0xf;
            [
                r as f32 / 15.0,
                g as f32 / 15.0,
                b as f32 / 15.0,
                a as f32 / 15.0,
            ]
        }
        _ => {
            let r = (v >> 11) & 0x1f;
            let g = (v >> 6) & 0x1f;
            let b = (v >> 1) & 0x1f;
            let a = v & 0x1;
            [r as f32 / 31.0, g as f32 / 31.0, b as f32 / 31.0, a as f32]
        }
    }
}

/// Reads one component of a normalized source type, mapping integer ranges to `[0, 1]`.
fn read_component(bytes: Option<&[u8]>, offset: usize, comp_bytes: usize, ty: TexDataType) -> f32 {
    let Some(bytes) = bytes else {
        return 0.0;
    };
    match (ty, comp_bytes) {
        (TexDataType::UnsignedByte, 1) => from_u8(bytes.get(offset).copied().unwrap_or(0)),
        (TexDataType::Byte, 1) => {
            (bytes.get(offset).copied().unwrap_or(0) as i8 as f32 / 127.0).clamp(-1.0, 1.0)
        }
        (TexDataType::UnsignedShort, 2) => read_u16(bytes, offset) as f32 / 65535.0,
        (TexDataType::Short, 2) => {
            (read_u16(bytes, offset) as i16 as f32 / 32767.0).clamp(-1.0, 1.0)
        }
        (TexDataType::UnsignedInt, 4) => read_u32(bytes, offset) as f32 / 4_294_967_295.0,
        (TexDataType::Int, 4) => {
            (read_u32(bytes, offset) as i32 as f32 / 2_147_483_647.0).clamp(-1.0, 1.0)
        }
        (TexDataType::HalfFloat, 2) => f16_to_f32(read_u16(bytes, offset)),
        _ => f32::from_bits(read_u32(bytes, offset)),
    }
}

/// Reads one component without normalization, for `isampler`/`usampler` and depth stencil.
fn read_component_raw(
    bytes: Option<&[u8]>,
    offset: usize,
    comp_bytes: usize,
    ty: TexDataType,
) -> f32 {
    let Some(bytes) = bytes else {
        return 0.0;
    };
    match (ty, comp_bytes) {
        (TexDataType::UnsignedByte, 1) => bytes.get(offset).copied().unwrap_or(0) as f32,
        (TexDataType::Byte, 1) => bytes.get(offset).copied().unwrap_or(0) as i8 as f32,
        (TexDataType::UnsignedShort, 2) => read_u16(bytes, offset) as f32,
        (TexDataType::Short, 2) => read_u16(bytes, offset) as i16 as f32,
        (TexDataType::UnsignedInt, 4) => read_u32(bytes, offset) as f32,
        (TexDataType::Int, 4) => read_u32(bytes, offset) as i32 as f32,
        (TexDataType::HalfFloat, 2) => f16_to_f32(read_u16(bytes, offset)),
        _ => f32::from_bits(read_u32(bytes, offset)),
    }
}

/// Decodes a client pixel array into RGBA texels, padding short buffers with zero bytes.
fn decode_texels(
    width: u32,
    height: u32,
    format: TexFormat,
    ty: TexDataType,
    bytes: Option<&[u8]>,
    unpack: UnpackParams,
) -> TexelData {
    decode_src_texels(
        width,
        height,
        1,
        SrcFormat::from_internal(format),
        ty,
        format,
        bytes,
        unpack,
        false,
        false,
    )
    .unwrap_or_else(|_| {
        if format == TexFormat::Rgba16F {
            let count = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(4);
            TexelData::F16(vec![0; count])
        } else {
            zeroed_texels(width, height, format.is_float())
        }
    })
}

impl SrcFormat {
    /// The client-side channel layout implied by an internal format, for legacy uploads.
    fn from_internal(format: TexFormat) -> Self {
        match format {
            TexFormat::Rgba8
            | TexFormat::Rgba16F
            | TexFormat::Rgba32F
            | TexFormat::Srgb8Alpha8
            | TexFormat::Rgba8I
            | TexFormat::Rgba8Ui
            | TexFormat::Rgba16I
            | TexFormat::Rgba16Ui
            | TexFormat::Rgba32I
            | TexFormat::Rgba32Ui => Self::Rgba,
            TexFormat::Rgb8 | TexFormat::Srgb8 => Self::Rgb,
            TexFormat::Alpha8 => Self::Alpha,
            TexFormat::Luminance8 => Self::Luminance,
            TexFormat::LuminanceAlpha8 => Self::LuminanceAlpha,
            TexFormat::R8
            | TexFormat::R8I
            | TexFormat::R8Ui
            | TexFormat::R16I
            | TexFormat::R16Ui
            | TexFormat::R32I
            | TexFormat::R32Ui => Self::Red,
            TexFormat::Rg8
            | TexFormat::Rg8I
            | TexFormat::Rg8Ui
            | TexFormat::Rg16I
            | TexFormat::Rg16Ui
            | TexFormat::Rg32I
            | TexFormat::Rg32Ui => Self::Rg,
            TexFormat::Depth32F => Self::Depth,
            TexFormat::Depth24Stencil8 => Self::DepthStencil,
        }
    }
}

/// True when a client `format` enum names one of the GLES 3.0 integer channel layouts.
fn is_integer_client_format(src_format: u32) -> bool {
    SrcFormat::from_gl(src_format).is_some_and(SrcFormat::is_integer)
}

/// True when decoded texels are stored as `f32` (16 B each) instead of `u8` (4 B each).
fn decode_stores_f32(internal: TexFormat, integer_src: bool, ty: TexDataType) -> bool {
    internal.is_float()
        || internal.is_integer()
        || integer_src
        || matches!(ty, TexDataType::Float | TexDataType::HalfFloat)
}

/// Client bytes that already are the stored RGBA texels, with no unpack transform applied.
/// Only a plain top-down `RGBA` upload of `RGBA8`/`RGBA32F` qualifies: `flip_y`,
/// `premultiply_alpha`, a row length or any skip would move bytes, and a padded row stride
/// means the source is not one contiguous image.
#[allow(clippy::too_many_arguments)]
fn direct_upload(
    width: u32,
    height: u32,
    internal: TexFormat,
    src: SrcFormat,
    ty: TexDataType,
    data: Option<&[u8]>,
    unpack: UnpackParams,
    is_3d: bool,
) -> Option<TexelData> {
    if unpack.flip_y
        || unpack.premultiply_alpha
        || unpack.row_length != 0
        || unpack.skip_pixels != 0
        || unpack.skip_rows != 0
        || (is_3d && (unpack.image_height != 0 || unpack.skip_images != 0))
    {
        return None;
    }
    let bytes = data?;
    let texel_bytes = match (internal, src, ty) {
        (TexFormat::Rgba8, SrcFormat::Rgba, TexDataType::UnsignedByte) => 4,
        (TexFormat::Rgba16F, SrcFormat::Rgba, TexDataType::HalfFloat) => 8,
        (TexFormat::Rgba32F, SrcFormat::Rgba, TexDataType::Float) => 16,
        _ => return None,
    };
    let row_bytes = (width as usize).checked_mul(texel_bytes)?;
    // A row padded for `GL_UNPACK_ALIGNMENT` is not contiguous, so the general decoder runs.
    if aligned_stride(row_bytes, unpack.alignment) != row_bytes {
        return None;
    }
    let len = row_bytes.checked_mul(height as usize)?;
    if bytes.len() != len {
        return None;
    }
    Some(match texel_bytes {
        4 => TexelData::U8(bytes.to_vec()),
        8 => TexelData::F16(
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect(),
        ),
        // `Float` storage is a raw bit copy of each 32-bit component, so no decode is needed.
        _ => TexelData::F32(
            bytes
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        ),
    })
}

/// Decodes `depth` client images into RGBA texels in the storage `internal` asks for.
/// `is_3d` gates `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT`, which ES 3.0 defines only for
/// `texImage3D`/`texSubImage3D` transfers and ignores for 2D and cube uploads.
#[allow(clippy::too_many_arguments)]
fn decode_src_texels(
    width: u32,
    height: u32,
    depth: u32,
    src: SrcFormat,
    ty: TexDataType,
    internal: TexFormat,
    bytes: Option<&[u8]>,
    unpack: UnpackParams,
    require_full: bool,
    is_3d: bool,
) -> Result<TexelData, u32> {
    let depth = depth.max(1);
    let integer = src.is_integer() || internal.is_integer();
    let depth_src = src.is_depth();
    let float_out = decode_stores_f32(internal, src.is_integer(), ty);
    let comps = src.channels();
    let (_, comp_bytes, packed) = type_layout(comps, ty);
    // A packed 24:8 `DEPTH_STENCIL` texel is one 32-bit word, not four channels.
    let packed_depth = src == SrcFormat::DepthStencil && ty == TexDataType::UnsignedInt248;
    let texel_bytes = if packed_depth {
        4
    } else if packed {
        2
    } else {
        comps * comp_bytes
    };
    let row_texels = if unpack.row_length > 0 {
        unpack.row_length
    } else {
        width as usize
    };
    let stride = aligned_stride(row_texels.saturating_mul(texel_bytes), unpack.alignment);
    let (image_height, skip_images) = if is_3d {
        (unpack.image_height, unpack.skip_images)
    } else {
        (0, 0)
    };
    let image_rows = if image_height > 0 {
        image_height as usize
    } else {
        height as usize
    };
    let image_stride = stride.saturating_mul(image_rows);
    if require_full {
        if let Some(bytes) = bytes {
            let last_image = skip_images as usize + depth as usize - 1;
            let last_row = unpack
                .skip_rows
                .saturating_add(image_rows.saturating_sub(1));
            let required = last_image
                .saturating_mul(image_stride)
                .saturating_add(last_row.saturating_mul(stride))
                .saturating_add(unpack.skip_pixels.saturating_mul(texel_bytes))
                .saturating_add(width as usize * texel_bytes);
            if bytes.len() < required {
                return Err(GL_INVALID_VALUE);
            }
        }
    }
    let mut out = if internal == TexFormat::Rgba16F {
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth as usize);
        TexelData::F16(vec![0; texels * 4])
    } else {
        zeroed_texels_depth(width, height, depth, float_out)
    };
    // Plain RGBA8 client bytes are already the stored RGBA8 texel bytes: copy rows directly
    // instead of decoding and re-encoding every channel through `write_texel`.
    if !float_out
        && !integer
        && !depth_src
        && src == SrcFormat::Rgba
        && ty == TexDataType::UnsignedByte
        && !unpack.premultiply_alpha
    {
        if let (TexelData::U8(out_bytes), Some(bytes)) = (&mut out, bytes) {
            let row_bytes = (width as usize).saturating_mul(4);
            let image_bytes = row_bytes.saturating_mul(height as usize);
            for image in 0..depth as usize {
                let src_image = skip_images as usize + image;
                let dst_image = image.saturating_mul(image_bytes);
                for row in 0..height as usize {
                    let src_row = if unpack.flip_y {
                        height as usize - 1 - row
                    } else {
                        row
                    };
                    let row_start = src_image
                        .saturating_mul(image_stride)
                        .saturating_add(
                            unpack
                                .skip_rows
                                .saturating_add(src_row)
                                .saturating_mul(stride),
                        )
                        .saturating_add(unpack.skip_pixels.saturating_mul(4));
                    let dst = dst_image.saturating_add(row.saturating_mul(row_bytes));
                    let copy = row_bytes.min(bytes.len().saturating_sub(row_start));
                    if copy > 0 {
                        if let Some(dst_row) = out_bytes.get_mut(dst..dst.saturating_add(copy)) {
                            dst_row.copy_from_slice(&bytes[row_start..row_start + copy]);
                        }
                    }
                }
            }
        }
        return Ok(out);
    }
    for image in 0..depth as usize {
        let src_image = skip_images as usize + image;
        for row in 0..height as usize {
            let src_row = if unpack.flip_y {
                height as usize - 1 - row
            } else {
                row
            };
            let row_start = src_image.saturating_mul(image_stride).saturating_add(
                unpack
                    .skip_rows
                    .saturating_add(src_row)
                    .saturating_mul(stride),
            );
            for col in 0..width as usize {
                let offset = row_start.saturating_add(
                    unpack
                        .skip_pixels
                        .saturating_add(col)
                        .saturating_mul(texel_bytes),
                );
                let rgba = if packed_depth {
                    let v = read_u32(bytes.unwrap_or(&[]), offset);
                    let d = (v >> 8) as f32 * (1.0 / 16_777_215.0);
                    src.expand([d, 0.0, 0.0, 1.0])
                } else if packed {
                    packed_rgba(ty, read_u16(bytes.unwrap_or(&[]), offset))
                } else {
                    let mut c = [0.0f32; 4];
                    for (i, slot) in c.iter_mut().take(comps).enumerate() {
                        let at = offset.saturating_add(i * comp_bytes);
                        *slot = if integer {
                            read_component_raw(bytes, at, comp_bytes, ty)
                        } else {
                            read_component(bytes, at, comp_bytes, ty)
                        };
                    }
                    src.expand(c)
                };
                let mut rgba = rgba;
                if unpack.premultiply_alpha && !integer && !depth_src {
                    rgba[0] *= rgba[3];
                    rgba[1] *= rgba[3];
                    rgba[2] *= rgba[3];
                }
                let index = (image * height as usize + row) * width as usize + col;
                write_texel(&mut out, index, rgba);
            }
        }
    }
    Ok(out)
}

fn read_texel(data: &TexelData, index: usize) -> [f32; 4] {
    read_texel_fmt(data, TexFormat::Rgba8, index)
}

/// Reads one texel, expanding a compact payload through `format` so the result matches the
/// RGBA texels the equivalent `U8`/`F32` storage would have held.
fn read_texel_fmt(data: &TexelData, format: TexFormat, index: usize) -> [f32; 4] {
    match data {
        TexelData::U8(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => [from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), from_u8(s[3])],
                None => [0.0; 4],
            }
        }
        TexelData::F32(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => [s[0], s[1], s[2], s[3]],
                None => [0.0; 4],
            }
        }
        TexelData::F16(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => [
                    f16_to_f32(s[0]),
                    f16_to_f32(s[1]),
                    f16_to_f32(s[2]),
                    f16_to_f32(s[3]),
                ],
                None => [0.0; 4],
            }
        }
        TexelData::Depth(d) => match d.get(index) {
            Some(&v) => [v, v, v, 1.0],
            None => [0.0; 4],
        },
        TexelData::R8(d) => match d.get(index) {
            Some(&v) => {
                let v = from_u8(v);
                match format {
                    TexFormat::Alpha8 => [0.0, 0.0, 0.0, v],
                    TexFormat::Luminance8 => [v, v, v, 1.0],
                    _ => [v, 0.0, 0.0, 1.0],
                }
            }
            None => [0.0; 4],
        },
        TexelData::Rg8(d) => {
            let base = index * 2;
            match d.get(base..base + 2) {
                Some(s) => {
                    let (r, g) = (from_u8(s[0]), from_u8(s[1]));
                    if format == TexFormat::LuminanceAlpha8 {
                        [r, r, r, g]
                    } else {
                        [r, g, 0.0, 1.0]
                    }
                }
                None => [0.0; 4],
            }
        }
        TexelData::Rgb8(d) => {
            let base = index * 3;
            match d.get(base..base + 3) {
                Some(s) => [from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), 1.0],
                None => [0.0; 4],
            }
        }
        TexelData::Rgb565(d) => match d.get(index) {
            Some(&v) => [
                from_u8(expand565_r(v)),
                from_u8(expand565_g(v)),
                from_u8(expand565_b(v)),
                1.0,
            ],
            None => [0.0; 4],
        },
    }
}

/// Reads one texel of `level`, applying the channel expansion its format needs.
fn read_level_texel(level: &MipLevel, index: usize) -> [f32; 4] {
    read_texel_fmt(&level.data, level.format, index)
}

/// Reads one texel of `level` as a register-returned `Lane4`, so callers avoid the
/// stack-returned `[f32; 4]` ABI and its XMM stack traffic.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn read_level_texel_lane_inline(level: &MipLevel, index: usize) -> Lane4 {
    match &level.data {
        TexelData::U8(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => {
                    Lane4::from_f32s(from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), from_u8(s[3]))
                }
                None => Lane4::zero(),
            }
        }
        TexelData::F32(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => Lane4::from_f32s(s[0], s[1], s[2], s[3]),
                None => Lane4::zero(),
            }
        }
        TexelData::F16(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => Lane4::from_f32s(
                    f16_to_f32(s[0]),
                    f16_to_f32(s[1]),
                    f16_to_f32(s[2]),
                    f16_to_f32(s[3]),
                ),
                None => Lane4::zero(),
            }
        }
        TexelData::Depth(d) => match d.get(index) {
            Some(&v) => Lane4::from_f32s(v, v, v, 1.0),
            None => Lane4::zero(),
        },
        TexelData::R8(d) => match d.get(index) {
            Some(&v) => {
                let v = from_u8(v);
                match level.format {
                    TexFormat::Alpha8 => Lane4::from_f32s(0.0, 0.0, 0.0, v),
                    TexFormat::Luminance8 => Lane4::from_f32s(v, v, v, 1.0),
                    _ => Lane4::from_f32s(v, 0.0, 0.0, 1.0),
                }
            }
            None => Lane4::zero(),
        },
        TexelData::Rg8(d) => {
            let base = index * 2;
            match d.get(base..base + 2) {
                Some(s) => {
                    let (r, g) = (from_u8(s[0]), from_u8(s[1]));
                    if level.format == TexFormat::LuminanceAlpha8 {
                        Lane4::from_f32s(r, r, r, g)
                    } else {
                        Lane4::from_f32s(r, g, 0.0, 1.0)
                    }
                }
                None => Lane4::zero(),
            }
        }
        TexelData::Rgb8(d) => {
            let base = index * 3;
            match d.get(base..base + 3) {
                Some(s) => Lane4::from_f32s(from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), 1.0),
                None => Lane4::zero(),
            }
        }
        TexelData::Rgb565(d) => match d.get(index) {
            Some(&v) => Lane4::from_f32s(
                from_u8(expand565_r(v)),
                from_u8(expand565_g(v)),
                from_u8(expand565_b(v)),
                1.0,
            ),
            None => Lane4::zero(),
        },
    }
}

/// Host replay of [`read_level_texel_lane_inline`].
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn read_level_texel_lane_inline(level: &MipLevel, index: usize) -> Lane4 {
    let c = read_level_texel(level, index);
    Lane4::from_f32s(c[0], c[1], c[2], c[3])
}

/// Outlined register-returned texel fetch, so callers keep its format match out of their
/// frame and receive the four channels in one XMM register instead of a stack buffer.
#[inline(never)]
fn read_level_texel_lane(level: &MipLevel, index: usize) -> Lane4 {
    read_level_texel_lane_inline(level, index)
}

/// The four 32-bit channel words of a `Lane4`, without a stack array.
#[inline(always)]
fn lane_bits(l: Lane4) -> (u32, u32, u32, u32) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        (
            i32x4_extract_lane::<0>(l.0) as u32,
            i32x4_extract_lane::<1>(l.0) as u32,
            i32x4_extract_lane::<2>(l.0) as u32,
            i32x4_extract_lane::<3>(l.0) as u32,
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        (l.0[0], l.0[1], l.0[2], l.0[3])
    }
}

/// Outlined register-word texel fetch, so callers keep only GPRs live across fetches.
#[inline(never)]
fn read_level_bits(level: &MipLevel, index: usize) -> (u32, u32, u32, u32) {
    lane_bits(read_level_texel_lane(level, index))
}

/// Outlined first-channel texel bits for depth sampling.
#[inline(never)]
fn read_depth_bits(level: &MipLevel, index: usize) -> u32 {
    lane0_f32(read_level_texel_lane(level, index)).to_bits()
}

/// Reads one texel of an sRGB level as linear RGBA, zero when out of bounds.
#[inline(always)]
fn read_level_srgb_lane(level: &MipLevel, index: usize) -> Lane4 {
    if level.is_srgb() {
        if let TexelData::U8(bytes) = &level.data {
            if let Some(px) = bytes.as_chunks::<4>().0.get(index) {
                return srgb_u8_to_lane4(*px);
            }
            return Lane4::zero();
        }
        return srgb_lane(read_level_texel_lane_inline(level, index));
    }
    read_level_texel_lane_inline(level, index)
}

/// Outlined sRGB-decoding texel fetch returning bit-encoded channels.
#[inline(never)]
fn read_level_srgb_bits(level: &MipLevel, index: usize) -> (u32, u32, u32, u32) {
    lane_bits(read_level_srgb_lane(level, index))
}

/// Outlined `wrap_coord` that carries the fraction as bits, keeping callers off XMM state.
#[inline(never)]
fn wrap_coord_bits(t_bits: u32, size: u32, mode: WrapMode) -> (usize, usize, u32) {
    let (a, b, frac) = wrap_coord(f32::from_bits(t_bits), size, mode);
    (a, b, frac.to_bits())
}

/// Outlined nearest wrap for a bit-encoded coordinate.
#[inline(never)]
fn wrap_nearest_bits(t_bits: u32, size: u32, mode: WrapMode) -> usize {
    let t = f32::from_bits(t_bits);
    wrap_index((t * size as f32).floor() as i64, size, mode)
}

/// Outlined reference-depth clamp returning f32 bits.
#[inline(never)]
fn clamp_ref_bits(bits: u32) -> u32 {
    let z = f32::from_bits(bits);
    let z = if !z.is_finite() {
        0.0
    } else if z < 0.0 {
        0.0
    } else if z > 1.0 {
        1.0
    } else {
        z
    };
    z.to_bits()
}

/// Outlined bilinear blend of four bit-encoded texels; exact match to `lerp4`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_layer_bits(
    a0: u32,
    a1: u32,
    a2: u32,
    a3: u32,
    b0: u32,
    b1: u32,
    b2: u32,
    b3: u32,
    c0: u32,
    c1: u32,
    c2: u32,
    c3: u32,
    d0: u32,
    d1: u32,
    d2: u32,
    d3: u32,
    fx_bits: u32,
    fy_bits: u32,
) -> [f32; 4] {
    let fx = f32::from_bits(fx_bits);
    let fy = f32::from_bits(fy_bits);
    let lerp = |a: u32, b: u32, c: u32, d: u32| {
        let (a, b, c, d) = (
            f32::from_bits(a),
            f32::from_bits(b),
            f32::from_bits(c),
            f32::from_bits(d),
        );
        let top = a + (b - a) * fx;
        let bot = c + (d - c) * fx;
        top + (bot - top) * fy
    };
    [
        lerp(a0, b0, c0, d0),
        lerp(a1, b1, c1, d1),
        lerp(a2, b2, c2, d2),
        lerp(a3, b3, c3, d3),
    ]
}

/// Outlined bilinear blend of four bit-encoded texels, returning a register `Lane4`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_layer_lane_bits(
    a0: u32,
    a1: u32,
    a2: u32,
    a3: u32,
    b0: u32,
    b1: u32,
    b2: u32,
    b3: u32,
    c0: u32,
    c1: u32,
    c2: u32,
    c3: u32,
    d0: u32,
    d1: u32,
    d2: u32,
    d3: u32,
    fx_bits: u32,
    fy_bits: u32,
) -> Lane4 {
    let out = blend_layer_bits(
        a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits, fy_bits,
    );
    Lane4::from_f32s(out[0], out[1], out[2], out[3])
}

/// Lane-wise `a + (b - a) * f`, matching scalar `lerp4` bit for bit.
#[inline(always)]
fn lerp_lane4(a: Lane4, b: Lane4, f: f32) -> Lane4 {
    a.add(b.sub(a).mul(Lane4::splat_f32(f)))
}

/// `lerp_lane4` with `f` already broadcast per lane.
#[inline(always)]
fn lerp_lane4_splat(a: Lane4, b: Lane4, f: Lane4) -> Lane4 {
    a.add(b.sub(a).mul(f))
}

/// Outlined texel compare on bit-encoded inputs.
#[inline(never)]
fn compare_depth_bits(func: u32, depth_bits: u32, ref_bits: u32) -> u32 {
    (compare_pass(func, f32::from_bits(depth_bits), f32::from_bits(ref_bits)) != 0.0) as u32
}

/// Outlined 2x2 shadow PCF blend on bit-encoded inputs.
#[inline(never)]
fn pcf_bits(c00: u32, c10: u32, c01: u32, c11: u32, fx_bits: u32, fy_bits: u32) -> f32 {
    let (c00, c10, c01, c11) = (c00 as f32, c10 as f32, c01 as f32, c11 as f32);
    let (fx, fy) = (f32::from_bits(fx_bits), f32::from_bits(fy_bits));
    let top = c00 + (c10 - c00) * fx;
    let bot = c01 + (c11 - c01) * fx;
    top + (bot - top) * fy
}

/// First lane of a `Lane4` without routing through a stack array.
#[inline(always)]
fn lane0_f32(l: Lane4) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        f32x4_extract_lane::<0>(l.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        l.to_f32s()[0]
    }
}

/// Applies the sRGB decode to all RGB channels of one texel.
#[inline(always)]
fn srgb_lane(c: Lane4) -> Lane4 {
    let v = c.to_f32s();
    Lane4::from_f32s(
        srgb_channel(v[0]),
        srgb_channel(v[1]),
        srgb_channel(v[2]),
        v[3],
    )
}

fn write_texel(data: &mut TexelData, index: usize, rgba: [f32; 4]) {
    let base = index * 4;
    match data {
        TexelData::U8(d) => {
            if let Some(s) = d.get_mut(base..base + 4) {
                for (slot, v) in s.iter_mut().zip(rgba) {
                    *slot = to_u8(v);
                }
            }
        }
        TexelData::F32(d) => {
            if let Some(s) = d.get_mut(base..base + 4) {
                for (slot, v) in s.iter_mut().zip(rgba) {
                    *slot = v;
                }
            }
        }
        TexelData::F16(d) => {
            if let Some(s) = d.get_mut(base..base + 4) {
                for (slot, v) in s.iter_mut().zip(rgba) {
                    *slot = f32_to_f16(v);
                }
            }
        }
        // Every write path calls `MipLevel::ensure_writable` first; a compact payload here
        // would mean a caller skipped that step, so the write is a no-op rather than a panic.
        TexelData::Depth(_)
        | TexelData::R8(_)
        | TexelData::Rg8(_)
        | TexelData::Rgb8(_)
        | TexelData::Rgb565(_) => {}
    }
}

fn blit(
    dst: &mut TexelData,
    dst_width: u32,
    src: &TexelData,
    src_width: u32,
    origin: (u32, u32),
    size: (u32, u32),
) {
    let (x0, y0) = origin;
    let (w, h) = size;
    if w == 0 || h == 0 {
        return;
    }
    // Plain RGBA8-to-RGBA8 copies are row moves; the scalar path handles short buffers.
    if let (TexelData::U8(dst_bytes), TexelData::U8(src_bytes)) = (&mut *dst, &*src) {
        let dw = dst_width as usize;
        let sw = src_width as usize;
        let row_bytes = (w as usize).saturating_mul(4);
        let src_needed = (h as usize - 1)
            .checked_mul(sw)
            .and_then(|v| v.checked_add(w as usize))
            .and_then(|v| v.checked_mul(4));
        let dst_needed = (y0 as usize)
            .checked_add(h as usize - 1)
            .and_then(|v| v.checked_mul(dw))
            .and_then(|v| v.checked_add(x0 as usize + w as usize))
            .and_then(|v| v.checked_mul(4));
        if src_needed.is_some_and(|n| n <= src_bytes.len())
            && dst_needed.is_some_and(|n| n <= dst_bytes.len())
        {
            for row in 0..h as usize {
                let src_start = row * sw * 4;
                let dst_start = ((y0 as usize + row) * dw + x0 as usize) * 4;
                dst_bytes[dst_start..dst_start + row_bytes]
                    .copy_from_slice(&src_bytes[src_start..src_start + row_bytes]);
            }
            return;
        }
    }
    for row in 0..h as usize {
        for col in 0..w as usize {
            let rgba = read_texel(src, row * src_width as usize + col);
            let index = (y0 as usize + row) * dst_width as usize + x0 as usize + col;
            write_texel(dst, index, rgba);
        }
    }
}

/// Zeroed output for one downsampled mip, keeping `Rgba16F` in `F16` storage.
fn zeroed_mip_target(
    width: u32,
    height: u32,
    depth: u32,
    format: TexFormat,
    src: &TexelData,
) -> TexelData {
    if format == TexFormat::Rgba16F {
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth.max(1) as usize);
        return TexelData::F16(vec![0; texels * 4]);
    }
    zeroed_texels_depth(width, height, depth, src.stores_float())
}

#[inline(never)]
fn downsample(src: &MipLevel, dw: u32, dh: u32, format: TexFormat) -> TexelData {
    let sw = src.width as usize;
    let sh = src.height as usize;
    if sw == 0 || sh == 0 {
        return zeroed_for_format(dw, dh, 1, format);
    }
    let mut out = zeroed_mip_target(dw, dh, 1, format, &src.data);
    for y in 0..dh as usize {
        for x in 0..dw as usize {
            let x0 = (x * 2).min(sw - 1);
            let x1 = (x * 2 + 1).min(sw - 1);
            let y0 = (y * 2).min(sh - 1);
            let y1 = (y * 2 + 1).min(sh - 1);
            let a = read_level_texel(src, y0 * sw + x0);
            let b = read_level_texel(src, y0 * sw + x1);
            let c = read_level_texel(src, y1 * sw + x0);
            let d = read_level_texel(src, y1 * sw + x1);
            let mut avg = [0.0f32; 4];
            for (i, slot) in avg.iter_mut().enumerate() {
                *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
            }
            write_texel(&mut out, y * dw as usize + x, avg);
        }
    }
    pack_decoded(out, format, dw, dh, 1)
}

/// 2x2 box filter of every layer independently, keeping the array layer count.
#[inline(never)]
fn downsample_layers(src: &MipLevel, dw: u32, dh: u32, format: TexFormat) -> TexelData {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let depth = src.depth.max(1) as usize;
    if sw == 0 || sh == 0 {
        return zeroed_for_format(dw, dh, depth as u32, format);
    }
    let mut out = zeroed_mip_target(dw, dh, depth as u32, format, &src.data);
    let src_layer = sw * sh;
    let dst_layer = dw as usize * dh as usize;
    for z in 0..depth {
        for y in 0..dh as usize {
            for x in 0..dw as usize {
                let x0 = (x * 2).min(sw - 1);
                let x1 = (x * 2 + 1).min(sw - 1);
                let y0 = (y * 2).min(sh - 1);
                let y1 = (y * 2 + 1).min(sh - 1);
                let base = z * src_layer;
                let a = read_level_texel(src, base + y0 * sw + x0);
                let b = read_level_texel(src, base + y0 * sw + x1);
                let c = read_level_texel(src, base + y1 * sw + x0);
                let d = read_level_texel(src, base + y1 * sw + x1);
                let mut avg = [0.0f32; 4];
                for (i, slot) in avg.iter_mut().enumerate() {
                    *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
                }
                write_texel(&mut out, z * dst_layer + y * dw as usize + x, avg);
            }
        }
    }
    pack_decoded(out, format, dw, dh, depth as u32)
}

/// 2x2x2 box filter across all three axes for a 3D level.
#[inline(never)]
fn downsample_3d(src: &MipLevel, dw: u32, dh: u32, dd: u32, format: TexFormat) -> TexelData {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let sd = src.depth.max(1) as usize;
    if sw == 0 || sh == 0 || sd == 0 {
        return zeroed_for_format(dw, dh, dd, format);
    }
    let mut out = zeroed_mip_target(dw, dh, dd, format, &src.data);
    let src_layer = sw * sh;
    let dst_layer = dw as usize * dh as usize;
    for z in 0..dd as usize {
        let z0 = (z * 2).min(sd - 1);
        let z1 = (z * 2 + 1).min(sd - 1);
        for y in 0..dh as usize {
            for x in 0..dw as usize {
                let x0 = (x * 2).min(sw - 1);
                let x1 = (x * 2 + 1).min(sw - 1);
                let y0 = (y * 2).min(sh - 1);
                let y1 = (y * 2 + 1).min(sh - 1);
                let mut avg = [0.0f32; 4];
                for dz in [z0, z1] {
                    let base = dz * src_layer;
                    let a = read_level_texel(src, base + y0 * sw + x0);
                    let b = read_level_texel(src, base + y0 * sw + x1);
                    let c = read_level_texel(src, base + y1 * sw + x0);
                    let d = read_level_texel(src, base + y1 * sw + x1);
                    for (i, slot) in avg.iter_mut().enumerate() {
                        *slot += (a[i] + b[i] + c[i] + d[i]) * 0.125;
                    }
                }
                write_texel(&mut out, z * dst_layer + y * dw as usize + x, avg);
            }
        }
    }
    pack_decoded(out, format, dw, dh, dd)
}

fn wrap_index(i: i64, size: u32, mode: WrapMode) -> usize {
    if size == 0 {
        return 0;
    }
    let n = size as i64;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => (i & (n - 1)) as usize,
        WrapMode::Repeat => i.rem_euclid(n) as usize,
        WrapMode::ClampToEdge => i.clamp(0, n - 1) as usize,
        WrapMode::MirroredRepeat => {
            let period = 2 * n;
            let m = i.rem_euclid(period);
            if m < n {
                m as usize
            } else {
                (period - 1 - m) as usize
            }
        }
    }
}

/// `wrap_index` over native `i32` integers; identical results for in-range operands.
#[inline(always)]
fn wrap_index_i32(i: i32, size: u32, mode: WrapMode) -> usize {
    debug_assert!(size > 0, "wrap_index_i32 requires a non-zero size");
    let n = size as i32;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => (i & (n - 1)) as usize,
        WrapMode::Repeat => i.rem_euclid(n) as usize,
        WrapMode::ClampToEdge => i.clamp(0, n - 1) as usize,
        WrapMode::MirroredRepeat => {
            let period = 2 * n;
            let m = i.rem_euclid(period);
            if m < n {
                m as usize
            } else {
                (period - 1 - m) as usize
            }
        }
    }
}

/// Narrows to the `i32` fast path when both operands fit, else falls back to `wrap_index`.
#[inline(always)]
fn wrap_index_narrow(i: i64, size: u32, mode: WrapMode) -> usize {
    if size == 0 || size > i32::MAX as u32 / 2 {
        return wrap_index(i, size, mode);
    }
    match i32::try_from(i) {
        Ok(v) => wrap_index_i32(v, size, mode),
        Err(_) => wrap_index(i, size, mode),
    }
}

/// `x - period * floor(x / period)`, the wrap every non-POT axis uses instead of `fmodf`.
/// The two fixups absorb division rounding so the result stays in `[0, period)`, as
/// `f32::rem_euclid` does; non-finite input stays NaN, also like `rem_euclid`.
#[inline(always)]
fn wrap_floor(x: f32, period: f32) -> f32 {
    let m = x - (x / period).floor() * period;
    let m = if m < 0.0 { m + period } else { m };
    if m >= period {
        m - period
    } else {
        m
    }
}

/// Continuous-axis mapping returning `(left, right, frac)` tap indices.
#[inline(always)]
fn wrap_coord(t: f32, size: u32, mode: WrapMode) -> (usize, usize, f32) {
    let n = size as f32;
    let x = t * n - 0.5;
    if size == 0 || size > i32::MAX as u32 / 2 || !(x.abs() < 1e9) {
        return wrap_coord_slow(t, size, mode);
    }
    if let WrapMode::MirroredRepeat = mode {
        let period = 2.0 * n;
        let m = wrap_floor(x, period);
        let xm = if m < n { m } else { period - 1.0 - m };
        let fl = xm.floor();
        let frac = xm - fl;
        let i = fl as i32;
        let (a, b) = if size.is_power_of_two() {
            let pmask = (2 * size - 1) as i32;
            let max = (size - 1) as i32;
            let mirror = |p: i32| if p <= max { p } else { pmask - p };
            (mirror(i & pmask), mirror(i.wrapping_add(1) & pmask))
        } else {
            let period_i = (2 * size) as i32;
            let n_i = size as i32;
            let wrap = |v: i32| {
                let r = v % period_i;
                let m = if r < 0 { r + period_i } else { r };
                if m < n_i {
                    m
                } else {
                    period_i - 1 - m
                }
            };
            (wrap(i), wrap(i.wrapping_add(1)))
        };
        return (a as usize, b as usize, frac);
    }
    let fl = x.floor();
    let frac = x - fl;
    let i = fl as i32;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => {
            let mask = (size - 1) as i32;
            (
                (i & mask) as usize,
                (i.wrapping_add(1) & mask) as usize,
                frac,
            )
        }
        WrapMode::Repeat => {
            let n_i = size as i32;
            let wrap = |v: i32| {
                let r = v % n_i;
                (if r < 0 { r + n_i } else { r }) as usize
            };
            (wrap(i), wrap(i.wrapping_add(1)), frac)
        }
        WrapMode::ClampToEdge => {
            let max = (size - 1) as i32;
            (
                i.max(0).min(max) as usize,
                i.wrapping_add(1).max(0).min(max) as usize,
                frac,
            )
        }
        WrapMode::MirroredRepeat => unreachable!(),
    }
}

/// Exact [`wrap_coord`] for zero-sized axes and coordinates past the `i32` range.
#[cold]
#[inline(never)]
fn wrap_coord_slow(t: f32, size: u32, mode: WrapMode) -> (usize, usize, f32) {
    wrap_coord_exact(t, size, mode)
}

/// Exact scalar axis mapping used when the fast `i32` path cannot apply.
fn wrap_coord_exact(t: f32, size: u32, mode: WrapMode) -> (usize, usize, f32) {
    let n = size as f32;
    let x = t * n - 0.5;
    match mode {
        WrapMode::MirroredRepeat => {
            let period = 2.0 * n;
            let m = wrap_floor(x, period);
            let xm = if m < n { m } else { period - 1.0 - m };
            let i0 = xm.floor();
            let frac = xm - i0;
            let i0 = i0 as i64;
            (
                wrap_index_narrow(i0, size, mode),
                wrap_index_narrow(i0.wrapping_add(1), size, mode),
                frac,
            )
        }
        _ => {
            let i0 = x.floor();
            let frac = x - i0;
            let i0 = i0 as i64;
            (
                wrap_index_narrow(i0, size, mode),
                wrap_index_narrow(i0.wrapping_add(1), size, mode),
                frac,
            )
        }
    }
}

/// One axis' wrap mode resolved once per quad, so each tap skips the mode dispatch.
#[derive(Clone, Copy)]
enum AxisWrap {
    /// Power-of-two repeat, holding `size - 1`: the tap is `i & mask`.
    PotRepeat(i32),
    /// Clamp to edge, holding `size - 1`: the tap is `i.clamp(0, max)`.
    Clamp(i32),
    /// Non-power-of-two repeat, holding `size`: the tap is `i.rem_euclid(size)`.
    NpotRepeat(i32),
    /// Mirrored repeat, holding `size`: mirrors in floats, so it keeps `wrap_coord`.
    Mirror(i32),
}

impl AxisWrap {
    #[inline(always)]
    fn mode(self) -> WrapMode {
        match self {
            Self::PotRepeat(_) | Self::NpotRepeat(_) => WrapMode::Repeat,
            Self::Clamp(_) => WrapMode::ClampToEdge,
            Self::Mirror(_) => WrapMode::MirroredRepeat,
        }
    }
}

/// Resolves `mode` for a `size`-texel axis once per quad; `size` is at most `MAX_TEXTURE_DIM`.
#[inline(always)]
fn axis_wrap(size: u32, mode: WrapMode) -> AxisWrap {
    let last = size.saturating_sub(1) as i32;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => AxisWrap::PotRepeat(last),
        WrapMode::Repeat => AxisWrap::NpotRepeat(last + 1),
        WrapMode::ClampToEdge => AxisWrap::Clamp(last),
        WrapMode::MirroredRepeat => AxisWrap::Mirror(last + 1),
    }
}

/// Bilinear tap pair and fraction for one axis, with no `i64` and no mode re-dispatch.
#[inline(always)]
fn axis_taps(wrap: AxisWrap, t: f32, size: u32) -> (usize, usize, f32) {
    let x = t * size as f32 - 0.5;
    let floor = x.floor();
    let frac = x - floor;
    let i0 = floor as i32;
    let i1 = i0.wrapping_add(1);
    // NaN, infinities and coordinates past `i32` keep the exact scalar mapping.
    let fast = x.abs() < 1e9;
    match wrap {
        AxisWrap::PotRepeat(mask) if fast => ((i0 & mask) as usize, (i1 & mask) as usize, frac),
        AxisWrap::Clamp(max) if fast => {
            (i0.clamp(0, max) as usize, i1.clamp(0, max) as usize, frac)
        }
        AxisWrap::NpotRepeat(n) if fast => {
            (i0.rem_euclid(n) as usize, i1.rem_euclid(n) as usize, frac)
        }
        AxisWrap::Mirror(n) => wrap_coord(t, n as u32, WrapMode::MirroredRepeat),
        _ => wrap_coord(t, size, wrap.mode()),
    }
}

/// Nearest tap index for one axis, with no `i64` and no mode re-dispatch.
#[inline(always)]
fn nearest_tap(wrap: AxisWrap, t: f32, size: u32) -> usize {
    let x = t * size as f32;
    let floor = x.floor();
    let i0 = floor as i32;
    let fast = x.abs() < 1e9;
    match wrap {
        AxisWrap::PotRepeat(mask) if fast => (i0 & mask) as usize,
        AxisWrap::Clamp(max) if fast => i0.clamp(0, max) as usize,
        AxisWrap::NpotRepeat(n) if fast => i0.rem_euclid(n) as usize,
        AxisWrap::Mirror(n) => wrap_index_narrow(floor as i64, n as u32, WrapMode::MirroredRepeat),
        _ => wrap_index_narrow(floor as i64, size, wrap.mode()),
    }
}

/// Four tap indices in the target's vector form: `v128` on wasm, `[usize; 4]` on host.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
type Tap4 = v128;
/// Four tap indices in the target's vector form: `v128` on wasm, `[usize; 4]` on host.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
type Tap4 = [usize; 4];

/// Bilinear taps for one axis: the left index, right index, and fraction per lane.
type QuadAxis = (Tap4, Tap4, Lane4);

/// The four tap indices as slice indices, for the cold lane-by-lane paths.
#[inline(always)]
fn tap_array(taps: Tap4) -> [usize; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        [
            i32x4_extract_lane::<0>(taps) as usize,
            i32x4_extract_lane::<1>(taps) as usize,
            i32x4_extract_lane::<2>(taps) as usize,
            i32x4_extract_lane::<3>(taps) as usize,
        ]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        taps
    }
}

/// One lane of a tap vector at a compile-time lane index.
#[inline(always)]
fn tap_lane<const L: usize>(taps: Tap4) -> usize {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        i32x4_extract_lane::<L>(taps) as usize
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        taps[L]
    }
}

/// Builds a tap vector from four slice indices, for the exact scalar fallbacks.
#[inline(always)]
fn tap4_from_array(taps: [usize; 4]) -> Tap4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        i32x4(
            taps[0] as i32,
            taps[1] as i32,
            taps[2] as i32,
            taps[3] as i32,
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        taps
    }
}

/// Integer tap rule for the wrap modes the wide kernels cover.
#[derive(Clone, Copy)]
enum FastWrap {
    /// Power-of-two repeat, holding `size - 1`: the tap is `i & mask`.
    PotRepeat(i32),
    /// Clamp to edge, holding `size - 1`: the tap is `i.max(0).min(max)`.
    Clamp(i32),
    /// Power-of-two mirrored repeat, holding `size - 1`: the tap mirrors over `2 * size`.
    PotMirroredRepeat(i32),
}

impl FastWrap {
    /// `None` for NPOT repeat and mirror, which keep the exact scalar wrap.
    #[inline(always)]
    fn new(wrap: AxisWrap) -> Option<Self> {
        match wrap {
            AxisWrap::PotRepeat(mask) => Some(Self::PotRepeat(mask)),
            AxisWrap::Clamp(max) => Some(Self::Clamp(max)),
            // A POT mirror is an exact texel-space bitmask wrap: no `fmodf`, no divide.
            AxisWrap::Mirror(size) if (size as u32).is_power_of_two() => {
                Some(Self::PotMirroredRepeat(size - 1))
            }
            AxisWrap::NpotRepeat(_) | AxisWrap::Mirror(_) => None,
        }
    }

    /// The `AxisWrap` this rule came from, for the exact fallback.
    #[inline(always)]
    fn axis(self) -> AxisWrap {
        match self {
            Self::PotRepeat(mask) => AxisWrap::PotRepeat(mask),
            Self::Clamp(max) => AxisWrap::Clamp(max),
            Self::PotMirroredRepeat(last) => AxisWrap::Mirror(last + 1),
        }
    }

    /// Axis size in texels: the inverse of the `size - 1` the rule holds.
    #[inline(always)]
    fn size(self) -> u32 {
        match self {
            Self::PotRepeat(last) | Self::Clamp(last) | Self::PotMirroredRepeat(last) => {
                last as u32 + 1
            }
        }
    }
}

/// Resolves one wrap mode to its integer `FastWrap` rule, matching `axis_wrap` + `FastWrap::new`.
#[inline(always)]
fn fast_wrap(size: u32, mode: WrapMode) -> Option<FastWrap> {
    let last = size.saturating_sub(1) as i32;
    let wrapped_size = last as u32 + 1;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => Some(FastWrap::PotRepeat(last)),
        WrapMode::ClampToEdge => Some(FastWrap::Clamp(last)),
        WrapMode::MirroredRepeat if wrapped_size.is_power_of_two() => {
            Some(FastWrap::PotMirroredRepeat(last))
        }
        _ => None,
    }
}

/// Which integer wrap a [`TapRule`] applies to a floored texel coordinate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TapKind {
    PotRepeat,
    Clamp,
    PotMirror,
    /// Non-power-of-two repeat: the coordinate wraps into `[0, 1)` and the taps wrap by select.
    NpotRepeat,
    /// Non-power-of-two mirror: the coordinate mirrors into `[0, 1)` and the taps clamp.
    NpotMirror,
}

/// Integer tap rule of one axis, matched once per batch instead of once per quad.
#[derive(Clone, Copy)]
struct TapRule {
    kind: TapKind,
    /// `size - 1` under the mask, clamp and mirror rules; `size` under the NPOT rules.
    bound: i32,
}

impl TapRule {
    /// The rule behind a `FastWrap`, which already excludes NPOT repeat and mirror.
    #[inline(always)]
    fn new(wrap: FastWrap) -> Self {
        match wrap {
            FastWrap::PotRepeat(mask) => Self {
                kind: TapKind::PotRepeat,
                bound: mask,
            },
            FastWrap::Clamp(max) => Self {
                kind: TapKind::Clamp,
                bound: max,
            },
            FastWrap::PotMirroredRepeat(last) => Self {
                kind: TapKind::PotMirror,
                bound: last,
            },
        }
    }

    /// The rule behind any `AxisWrap`, including the NPOT repeat and mirror wraps.
    #[inline(always)]
    fn from_axis(wrap: AxisWrap) -> Self {
        match wrap {
            AxisWrap::PotRepeat(mask) => Self {
                kind: TapKind::PotRepeat,
                bound: mask,
            },
            AxisWrap::Clamp(max) => Self {
                kind: TapKind::Clamp,
                bound: max,
            },
            AxisWrap::NpotRepeat(size) => Self {
                kind: TapKind::NpotRepeat,
                bound: size,
            },
            AxisWrap::Mirror(size) if (size as u32).is_power_of_two() => Self {
                kind: TapKind::PotMirror,
                bound: size - 1,
            },
            AxisWrap::Mirror(size) => Self {
                kind: TapKind::NpotMirror,
                bound: size,
            },
        }
    }

    /// One tap index for a floored texel coordinate, on the host scalar fallback.
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    #[inline(always)]
    fn tap(self, i: i32) -> usize {
        match self.kind {
            TapKind::PotRepeat => (i & self.bound) as usize,
            TapKind::Clamp => i.max(0).min(self.bound) as usize,
            TapKind::PotMirror => mirror_tap(i, self.bound),
            TapKind::NpotRepeat | TapKind::NpotMirror => i.max(0).min(self.bound - 1) as usize,
        }
    }

    /// The two tap vectors of four floored coordinates.
    #[inline(always)]
    fn taps(self, fl: Lane4) -> (Tap4, Tap4) {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // Every caller proves `|floor| < 1e9`, so the bounded trunc is exact and
            // `i0 + 1` stays inside `i32`; see `trunc_i32_bounded_v128`.
            let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
            let i1 = i32x4_add(i0, i32x4_splat(1));
            let hi = i32x4_splat(self.bound);
            match self.kind {
                TapKind::PotRepeat => (v128_and(i0, hi), v128_and(i1, hi)),
                TapKind::Clamp => {
                    let lo = i32x4_splat(0);
                    (
                        i32x4_min(i32x4_max(i0, lo), hi),
                        i32x4_min(i32x4_max(i1, lo), hi),
                    )
                }
                TapKind::PotMirror => (mirror_taps(i0, self.bound), mirror_taps(i1, self.bound)),
                // `fast_taps_*` taps the NPOT kinds itself; clamping keeps this arm total.
                TapKind::NpotRepeat | TapKind::NpotMirror => npot_clamp_taps(self, fl),
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fls = fl.to_f32s();
            let mut lo = [0usize; 4];
            let mut hi = [0usize; 4];
            for l in 0..4 {
                let i = fls[l] as i32;
                lo[l] = self.tap(i);
                hi[l] = self.tap(i + 1);
            }
            (tap4_from_array(lo), tap4_from_array(hi))
        }
    }

    /// The two tap vectors of four NPOT repeat coordinates, all inside `0..size`.
    #[inline(always)]
    fn npot_repeat_taps(self, fl: Lane4) -> Option<(Tap4, Tap4)> {
        let n = self.bound;
        // `|fl| < 4n` keeps the wrap to two additions and three subtractions: no divide.
        if !fl.abs().lt(Lane4::splat_f32((4 * n) as f32)).mask_all() {
            return None;
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let zero = i32x4_splat(0);
            let n4 = i32x4_splat(n);
            let two_n = i32x4_splat(2 * n);
            let mut i = crate::math::trunc_i32_bounded_v128(fl.0);
            i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
            i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
            for _ in 0..3 {
                i = lane_select_i32(i, i32x4_sub(i, n4), i32x4_lt(i, n4));
            }
            let next = i32x4_add(i, i32x4_splat(1));
            Some((i, lane_select_i32(next, zero, i32x4_lt(next, n4))))
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fs = fl.to_f32s();
            let mut taps = [0usize; 4];
            let mut next = [0usize; 4];
            for l in 0..4 {
                let mut i = fs[l] as i32;
                if i < 0 {
                    i += 2 * n;
                }
                if i < 0 {
                    i += 2 * n;
                }
                while i >= n {
                    i -= n;
                }
                taps[l] = i as usize;
                next[l] = if i + 1 >= n { 0 } else { (i + 1) as usize };
            }
            Some((tap4_from_array(taps), tap4_from_array(next)))
        }
    }

    /// The two tap vectors and fraction of an NPOT mirrored axis, from its texel-space
    /// coordinate: the fold matches `wrap_floor`, so the fraction is the folded one.
    #[inline(always)]
    fn npot_mirror_taps(self, x: Lane4) -> Option<QuadAxis> {
        let n = self.bound;
        let two_n = 2 * n;
        // `|x| <= 2n` makes the fold exact with one fixup per side, as `wrap_floor` does.
        if !x.abs().le(Lane4::splat_f32(two_n as f32)).mask_all() {
            return None;
        }
        let period = Lane4::splat_f32(two_n as f32);
        let zero = Lane4::zero();
        let m = x.add(Lane4::select(x.lt(zero), period, zero));
        let m = m.sub(Lane4::select(m.ge(period), period, zero));
        let xm = Lane4::select(
            m.ge(Lane4::splat_f32(n as f32)),
            period.sub(Lane4::splat_f32(1.0)).sub(m),
            m,
        );
        let fl = xm.floor();
        // `floor(xm)` is `-1` or in `0..n`, and the clamp is exactly `wrap_index`'s mirror.
        let clamp = Self {
            kind: TapKind::Clamp,
            bound: n - 1,
        };
        let (t0, t1) = clamp.taps(fl);
        Some((t0, t1, xm.sub(fl)))
    }

    /// The single tap vector of an NPOT mirrored axis from the floored texel coordinate.
    #[inline(always)]
    fn npot_mirror_index(self, fl: Lane4) -> Option<Tap4> {
        let n = self.bound;
        let two_n = 2 * n;
        // `|fl| <= 2n` makes the integer fold exact, matching `wrap_index`'s mirror.
        if !fl.abs().le(Lane4::splat_f32(two_n as f32)).mask_all() {
            return None;
        }
        let period = Lane4::splat_f32(two_n as f32);
        let zero = Lane4::zero();
        let m = fl.add(Lane4::select(fl.lt(zero), period, zero));
        let m = m.sub(Lane4::select(m.ge(period), period, zero));
        let mirrored = m.ge(Lane4::splat_f32(n as f32));
        let idx = Lane4::select(mirrored, period.sub(Lane4::splat_f32(1.0)).sub(m), m);
        let fs = idx.to_f32s();
        Some(tap4_from_array([
            fs[0] as usize,
            fs[1] as usize,
            fs[2] as usize,
            fs[3] as usize,
        ]))
    }

    /// The single tap vector of four floored coordinates.
    #[inline(always)]
    fn tap4(self, fl: Lane4) -> Tap4 {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // Every caller proves `|floor| < 1e9`; see `trunc_i32_bounded_v128`.
            let i = crate::math::trunc_i32_bounded_v128(fl.0);
            match self.kind {
                TapKind::PotRepeat => v128_and(i, i32x4_splat(self.bound)),
                TapKind::Clamp => i32x4_min(i32x4_max(i, i32x4_splat(0)), i32x4_splat(self.bound)),
                TapKind::PotMirror => mirror_taps(i, self.bound),
                TapKind::NpotRepeat | TapKind::NpotMirror => {
                    i32x4_min(i32x4_max(i, i32x4_splat(0)), i32x4_splat(self.bound - 1))
                }
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fls = fl.to_f32s();
            tap4_from_array([
                self.tap(fls[0] as i32),
                self.tap(fls[1] as i32),
                self.tap(fls[2] as i32),
                self.tap(fls[3] as i32),
            ])
        }
    }

    /// Axis size in texels: the inverse of the `size - 1` (or `size`) the rule holds.
    #[inline(always)]
    fn size(self) -> u32 {
        match self.kind {
            TapKind::PotRepeat | TapKind::Clamp | TapKind::PotMirror => self.bound as u32 + 1,
            TapKind::NpotRepeat | TapKind::NpotMirror => self.bound as u32,
        }
    }

    /// Mirrors a continuous coordinate into `[0, 1)`: `odd(floor(c)) ? 1 - f : f`.
    #[inline(always)]
    fn mirror_coord(self, c: Lane4) -> Lane4 {
        if !matches!(self.kind, TapKind::PotMirror | TapKind::NpotMirror) {
            return c;
        }
        let p = c.floor();
        let f = c.sub(p);
        let one = Lane4::splat_f32(1.0);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // Only the POT-mirror arms reach this, and both guard `|c| < 1e9` first.
            let bit = v128_and(crate::math::trunc_i32_bounded_v128(p.0), i32x4_splat(1));
            let odd = Lane4(i32x4_ne(bit, i32x4_splat(0)));
            Lane4::select(odd, one.sub(f), f)
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let ps = p.to_f32s();
            let odd = Lane4::mask_from_bools([
                (ps[0] as i32) & 1 != 0,
                (ps[1] as i32) & 1 != 0,
                (ps[2] as i32) & 1 != 0,
                (ps[3] as i32) & 1 != 0,
            ]);
            Lane4::select(odd, one.sub(f), f)
        }
    }
}

/// Lane-wise `mask ? a : b` for canonical all-0/all-1 32-bit masks: one `vblendvps` on
/// x86-64 under `+relaxed-simd`, the 3-op `vpand`/`vpandn`/`vpor` bitselect otherwise.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn lane_select_i32(a: v128, b: v128, mask: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        i32x4_relaxed_laneselect(a, b, mask)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        v128_bitselect(a, b, mask)
    }
}

/// The clamped tap pair for the NPOT arms of `taps`, which no hot path reaches.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn npot_clamp_taps(rule: TapRule, fl: Lane4) -> (Tap4, Tap4) {
    TapRule {
        kind: TapKind::Clamp,
        bound: rule.bound - 1,
    }
    .taps(fl)
}

/// Mirrors four floored texel coordinates over `2n` with a bitmask, no `fmodf`, no divide.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn mirror_taps(i: v128, bound: i32) -> v128 {
    let mask = i32x4_splat(2 * bound + 1);
    let p = v128_and(i, mask);
    // `p < n ? p : 2n - 1 - p`, with `n = bound + 1`; both halves are exact integers.
    lane_select_i32(p, i32x4_sub(mask, p), i32x4_lt(p, i32x4_splat(bound + 1)))
}

/// Mirrors one floored texel coordinate over `2n` with a bitmask, no `fmodf`, no divide.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn mirror_tap(i: i32, bound: i32) -> usize {
    let mask = 2 * bound + 1;
    let p = i & mask;
    if p <= bound {
        p as usize
    } else {
        (mask - p) as usize
    }
}

/// Bilinear taps for one axis from a lane vector, with no wrap-mode dispatch.
#[inline(always)]
fn fast_taps_rule(rule: TapRule, c: Lane4) -> Option<QuadAxis> {
    // A POT mirrored axis flips the coordinate first; its `i32` parity needs `|c| < 1e9`.
    let mirrored = rule.kind == TapKind::PotMirror;
    if mirrored && !c.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let c = if mirrored { rule.mirror_coord(c) } else { c };
    let size = Lane4::splat_f32(rule.size() as f32);
    let half = Lane4::splat_f32(0.5);
    let x = c.mul(size).sub(half);
    let fl = x.floor();
    // `|floor| < 1e9` implies `|x| < 1e9`, so it admits the same `i32` fast path.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let fr = x.sub(fl);
    match rule.kind {
        // The NPOT repeat keeps the raw fraction and wraps only the taps, which is exactly
        // `axis_taps`; the NPOT mirror folds the coordinate, so its fraction moves with it.
        TapKind::NpotRepeat => {
            let (t0, t1) = rule.npot_repeat_taps(fl)?;
            Some((t0, t1, fr))
        }
        TapKind::NpotMirror => rule.npot_mirror_taps(x),
        _ => {
            let (t0, t1) = rule.taps(fl);
            Some((t0, t1, fr))
        }
    }
}

/// Bilinear taps for the mask, clamp and POT-mirror axes, which are all `i32`-exact.
#[inline(always)]
fn fast_taps_pot(rule: TapRule, c: Lane4) -> Option<QuadAxis> {
    // A mirrored axis flips the coordinate first; its `i32` parity needs `|c| < 1e9`.
    let c = match rule.kind {
        TapKind::PotMirror if !c.abs().lt(Lane4::splat_f32(1e9)).mask_all() => return None,
        TapKind::PotMirror => rule.mirror_coord(c),
        _ => c,
    };
    let x = c.mul_sub(Lane4::splat_f32(rule.size() as f32), Lane4::splat_f32(0.5));
    let fl = x.floor();
    // `|floor| < 1e9` implies `|x| < 1e9`, so it admits the same `i32` fast path.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let fr = x.sub(fl);
    let (t0, t1) = rule.taps(fl);
    Some((t0, t1, fr))
}

/// Bilinear taps for one `FastWrap` axis from a lane vector.
#[inline(always)]
fn fast_taps_lane(wrap: FastWrap, c: Lane4) -> Option<QuadAxis> {
    fast_taps_pot(TapRule::new(wrap), c)
}

/// `(repeat, bound)` of a plain POT repeat or clamp rule; `None` for mirror and NPOT kinds.
#[inline(always)]
fn plain_tap_rule(rule: TapRule) -> Option<(bool, i32)> {
    match rule.kind {
        TapKind::PotRepeat => Some((true, rule.bound)),
        TapKind::Clamp => Some((false, rule.bound)),
        _ => None,
    }
}

/// Bilinear taps for one plain POT repeat or clamp axis from its bound.
#[inline(always)]
fn fast_taps_plain_bound(c: Lane4, bound: i32, repeat: bool) -> Option<QuadAxis> {
    let x = c.mul_sub(Lane4::splat_f32((bound + 1) as f32), Lane4::splat_f32(0.5));
    let fl = x.floor();
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let (t0, t1) = pot_axis_plain_bound(fl, bound, repeat);
    Some((t0, t1, x.sub(fl)))
}

/// Both axes' bilinear taps for one plain POT quad with a single range guard.
#[inline(always)]
fn fast_taps_pot_pair_dyn(
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let x = u.mul_sub(Lane4::splat_f32((x_bound + 1) as f32), half);
    let y = v.mul_sub(Lane4::splat_f32((y_bound + 1) as f32), half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Bilinear taps for one `AxisWrap` axis from a lane vector, NPOT wraps included.
#[inline(always)]
fn fast_taps_axis(wrap: AxisWrap, c: Lane4) -> Option<QuadAxis> {
    fast_taps_rule(TapRule::from_axis(wrap), c)
}

/// Nearest taps for one axis from a lane vector, with no wrap-mode dispatch.
#[inline(always)]
fn nearest_rule_4(rule: TapRule, c: Lane4) -> Option<Tap4> {
    if rule.kind == TapKind::Clamp {
        return Some(clamp_nearest_taps(c, rule.bound));
    }
    let fl = c.mul(Lane4::splat_f32(rule.size() as f32)).floor();
    // The same `i32` guard `nearest_tap_4` uses, so the results stay bit-identical.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    match rule.kind {
        TapKind::NpotRepeat => rule.npot_repeat_taps(fl).map(|taps| taps.0),
        TapKind::NpotMirror => rule.npot_mirror_index(fl),
        _ => Some(rule.tap4(fl)),
    }
}

/// Nearest taps for the mask, clamp and POT-mirror axes, which are all `i32`-exact.
#[inline(always)]
fn nearest_tap4_pot(rule: TapRule, c: Lane4) -> Option<Tap4> {
    if rule.kind == TapKind::Clamp {
        return Some(clamp_nearest_taps(c, rule.bound));
    }
    let fl = c.mul(Lane4::splat_f32(rule.size() as f32)).floor();
    // The same `i32` guard `nearest_tap_4` uses, so the results stay bit-identical.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    Some(rule.tap4(fl))
}

/// Nearest taps for one fast wrap axis from its floored coordinate.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn nearest_axis_fast(wrap: FastWrap, fl: Lane4) -> Tap4 {
    let i = crate::math::trunc_i32_bounded_v128(fl.0);
    match wrap {
        FastWrap::PotRepeat(mask) => v128_and(i, i32x4_splat(mask)),
        FastWrap::Clamp(max) => i32x4_min(i32x4_max(i, i32x4_splat(0)), i32x4_splat(max)),
        FastWrap::PotMirroredRepeat(last) => mirror_taps(i, last),
    }
}

/// Bilinear taps for one `FastWrap` axis, or `None` past the exact `i32` tap range.
#[inline(always)]
fn fast_taps_4(wrap: FastWrap, coords: [f32; 4]) -> Option<QuadAxis> {
    fast_taps_lane(
        wrap,
        Lane4::from_f32s(coords[0], coords[1], coords[2], coords[3]),
    )
}

/// Bilinear tap pairs and fractions for four lanes, dispatching on `wrap` once per quad.
#[inline(always)]
fn axis_taps_4(wrap: AxisWrap, coords: [f32; 4], size: u32) -> QuadAxis {
    match FastWrap::new(wrap).and_then(|fast| fast_taps_4(fast, coords)) {
        Some(taps) => taps,
        None => axis_taps_4_exact(wrap, coords, size),
    }
}

/// Cold lane-by-lane taps for coordinates past the `i32` path and short buffers.
#[inline(never)]
fn axis_taps_4_exact(wrap: AxisWrap, coords: [f32; 4], size: u32) -> QuadAxis {
    let taps: [(usize, usize, f32); 4] = core::array::from_fn(|l| axis_taps(wrap, coords[l], size));
    (
        tap4_from_array(core::array::from_fn(|l| taps[l].0)),
        tap4_from_array(core::array::from_fn(|l| taps[l].1)),
        Lane4::from_f32s(taps[0].2, taps[1].2, taps[2].2, taps[3].2),
    )
}

/// Nearest tap indices for four lanes, dispatching on `wrap` once per quad.
#[inline(always)]
fn nearest_tap_4(wrap: AxisWrap, coords: [f32; 4], size: u32) -> [usize; 4] {
    nearest_tap_4_lane(
        wrap,
        Lane4::from_f32s(coords[0], coords[1], coords[2], coords[3]),
        size,
    )
}

/// Nearest tap indices from a lane vector, vectorizing the bounded wraps on wasm.
#[inline(always)]
fn nearest_tap_4_lane(wrap: AxisWrap, c: Lane4, size: u32) -> [usize; 4] {
    match nearest_rule_4(TapRule::from_axis(wrap), c) {
        Some(taps) => tap_array(taps),
        None => nearest_tap_4_exact(wrap, c.to_f32s(), size),
    }
}

/// Cold lane-by-lane nearest taps for NPOT repeat, mirror, and out-of-range coords.
#[cold]
#[inline(never)]
fn nearest_tap_4_exact(wrap: AxisWrap, coords: [f32; 4], size: u32) -> [usize; 4] {
    core::array::from_fn(|l| nearest_tap(wrap, coords[l], size))
}

fn fetch_texel(level: &MipLevel, x: usize, y: usize) -> [f32; 4] {
    let w = level.width as usize;
    let h = level.height as usize;
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let index = y.min(h - 1) * w + x.min(w - 1);
    if level.is_srgb() {
        if let TexelData::U8(bytes) = &level.data {
            if let Some(px) = bytes.as_chunks::<4>().0.get(index) {
                return [
                    SRGB_TO_LINEAR[px[0] as usize],
                    SRGB_TO_LINEAR[px[1] as usize],
                    SRGB_TO_LINEAR[px[2] as usize],
                    from_u8(px[3]),
                ];
            }
            return [0.0; 4];
        }
        return srgb_rgba(read_level_texel(level, index));
    }
    read_level_texel(level, index)
}

fn lerp4(a: [f32; 4], b: [f32; 4], f: f32) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = a[i] + (b[i] - a[i]) * f;
    }
    out
}

fn sample_level(
    level: &MipLevel,
    s: f32,
    t: f32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    if level.width == 0 || level.height == 0 {
        return [0.0; 4];
    }
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_index((s * level.width as f32).floor() as i64, level.width, wrap_s);
            let yi = wrap_index(
                (t * level.height as f32).floor() as i64,
                level.height,
                wrap_t,
            );
            fetch_texel(level, xi, yi)
        }
        FilterMode::Linear => {
            let (x0, x1, fx) = wrap_coord(s, level.width, wrap_s);
            let (y0, y1, fy) = wrap_coord(t, level.height, wrap_t);
            let top = lerp4(fetch_texel(level, x0, y0), fetch_texel(level, x1, y0), fx);
            let bot = lerp4(fetch_texel(level, x0, y1), fetch_texel(level, x1, y1), fx);
            lerp4(top, bot, fy)
        }
    }
}

/// Samples one U8 level for a single lane without per-texel enum dispatch.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn sample_level_u8(
    bytes: &[u8],
    width: u32,
    height: u32,
    s: f32,
    t: f32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    if width == 0 || height == 0 {
        return [0.0; 4];
    }
    let w = width as usize;
    let ws = axis_wrap(width, wrap_s);
    let wt = axis_wrap(height, wrap_t);
    match filter {
        FilterMode::Nearest => {
            let xi = nearest_tap(ws, s, width);
            let yi = nearest_tap(wt, t, height);
            let c = texel_lane(bytes, yi * w + xi).to_f32s();
            [
                c[0] * INV_255,
                c[1] * INV_255,
                c[2] * INV_255,
                c[3] * INV_255,
            ]
        }
        FilterMode::Linear => {
            let (x0, x1, fx) = axis_taps(ws, s, width);
            let (y0, y1, fy) = axis_taps(wt, t, height);
            let r0 = y0 * w;
            let r1 = y1 * w;
            let c00 = texel_lane(bytes, r0 + x0).to_f32s();
            let c10 = texel_lane(bytes, r0 + x1).to_f32s();
            let c01 = texel_lane(bytes, r1 + x0).to_f32s();
            let c11 = texel_lane(bytes, r1 + x1).to_f32s();
            // Blend in unnormalized texel units and scale once, saving three multiplies.
            let mut out = [0.0f32; 4];
            for (i, slot) in out.iter_mut().enumerate() {
                let top = c00[i] + (c10[i] - c00[i]) * fx;
                let bot = c01[i] + (c11[i] - c01[i]) * fx;
                *slot = (top + (bot - top) * fy) * INV_255;
            }
            out
        }
    }
}

/// Reads one RGBA texel as an unnormalized `0..=255` lane, zero when out of bounds.
#[cfg(test)]
#[inline(always)]
fn texel_lane(bytes: &[u8], index: usize) -> Lane4 {
    let base = index * 4;
    match bytes.get(base..base + 4) {
        Some(px) => Lane4::from_f32s(px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32),
        None => Lane4::zero(),
    }
}

/// Samples one U8 level for all four lanes, resolving both wrap modes once per quad.
#[allow(clippy::too_many_arguments)]
fn sample_level_u8_quad(
    bytes: &[u8],
    width: u32,
    height: u32,
    us: [f32; 4],
    vs: [f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    let w = width as usize;
    if w == 0 || height == 0 {
        return [Lane4::zero(); 4];
    }
    // Every tap index stays below `w * height`; a short buffer takes the zero-filling
    // general path instead of the unchecked POT loads.
    let (pixels, _) = bytes.as_chunks::<4>();
    let ws = axis_wrap(width, wrap_s);
    let wt = axis_wrap(height, wrap_t);
    match filter {
        // Every linear U8 level runs the same TMU kernel the 16-wide batch uses, so a quad
        // never mixes formulas with its neighbours; POT levels keep the shift/mask gather.
        FilterMode::Linear => {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            match (FastWrap::new(ws), FastWrap::new(wt)) {
                (Some(fs), Some(ft)) if w.is_power_of_two() && height.is_power_of_two() => {
                    sample_u8_linear_pot_quad(pixels, w, height, u, v, fs, ft)
                }
                _ => sample_u8_linear_npot_quad(pixels, w, height, u, v, ws, wt),
            }
        }
        FilterMode::Nearest => sample_u8_nearest_quad(pixels, w, ws, wt, us, vs, width, height),
    }
}

/// `sample_level_u8_quad` writing quad `q` straight into `out`, with no color array in
/// the caller's frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_level_u8_quad_into(
    bytes: &[u8],
    width: u32,
    height: u32,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let w = width as usize;
    if w == 0 || height == 0 {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    let (pixels, _) = bytes.as_chunks::<4>();
    let ws = axis_wrap(width, wrap_s);
    let wt = axis_wrap(height, wrap_t);
    match filter {
        FilterMode::Linear => {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            match (FastWrap::new(ws), FastWrap::new(wt)) {
                (Some(fs), Some(ft)) if w.is_power_of_two() && height.is_power_of_two() => {
                    sample_u8_linear_pot_quad_into(pixels, w, height, u, v, fs, ft, out, q)
                }
                _ => sample_u8_linear_npot_quad_into(pixels, w, height, u, v, ws, wt, out, q),
            }
        }
        FilterMode::Nearest => {
            let color = sample_u8_nearest_quad(pixels, w, ws, wt, *us, *vs, width, height);
            write_quad_into(out, q, color);
        }
    }
}

/// Bilinear blend of one lane's four corner texels, RGBA packed in a single lane.
/// Both lerps stay unfused so the result is bit-identical to the scalar `lerp4` reference.
#[inline(always)]
fn blend_rgba(c00: Lane4, c10: Lane4, c01: Lane4, c11: Lane4, fx: f32, fy: f32) -> Lane4 {
    let fx4 = Lane4::splat_f32(fx);
    let fy4 = Lane4::splat_f32(fy);
    let top = c00.add(c10.sub(c00).mul(fx4));
    let bot = c01.add(c11.sub(c01).mul(fx4));
    top.add(bot.sub(top).mul(fy4))
}

/// `blend_rgba` with the two fractions already broadcast per lane.
#[inline(always)]
fn blend_rgba_splat(c00: Lane4, c10: Lane4, c01: Lane4, c11: Lane4, fx: Lane4, fy: Lane4) -> Lane4 {
    let top = c00.add(c10.sub(c00).mul(fx));
    let bot = c01.add(c11.sub(c01).mul(fx));
    top.add(bot.sub(top).mul(fy))
}

/// Broadcasts one lane of a `Lane4` to all four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn splat_lane4(v: Lane4, lane: usize) -> Lane4 {
    match lane & 3 {
        0 => Lane4(i32x4_shuffle::<0, 0, 0, 0>(v.0, v.0)),
        1 => Lane4(i32x4_shuffle::<1, 1, 1, 1>(v.0, v.0)),
        2 => Lane4(i32x4_shuffle::<2, 2, 2, 2>(v.0, v.0)),
        _ => Lane4(i32x4_shuffle::<3, 3, 3, 3>(v.0, v.0)),
    }
}

/// Host replay of [`splat_lane4`].
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn splat_lane4(v: Lane4, lane: usize) -> Lane4 {
    Lane4::splat_f32(v.to_f32s()[lane & 3])
}

/// Bilinear blend of the four corner texels of each lane, scaled to `0.0..=1.0`.
#[inline(always)]
fn blend_quad(pixels: &[[u8; 4]], w: usize, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let (x0, x1, fx) = x;
    let (y0, y1, fy) = y;
    let (x0, x1) = (tap_array(x0), tap_array(x1));
    let (y0, y1) = (tap_array(y0), tap_array(y1));
    let (fx, fy) = (fx.to_f32s(), fy.to_f32s());
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| {
        let r0 = y0[l] * w;
        let r1 = y1[l] * w;
        blend_rgba(
            fetch_u8_lane(pixels, r0 + x0[l]),
            fetch_u8_lane(pixels, r0 + x1[l]),
            fetch_u8_lane(pixels, r1 + x0[l]),
            fetch_u8_lane(pixels, r1 + x1[l]),
            fx[l],
            fy[l],
        )
    };
    let px = Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)]);
    core::array::from_fn(|c| px[c].mul(scale))
}

/// Gathers the four masked tap words of one quad into per-pixel vectors.
#[inline(always)]
fn masked_taps(
    pixels: &[[u8; 4]],
    w_shift: u32,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    if pixels.is_empty() {
        return ([0; 4], [0; 4], [0; 4], [0; 4]);
    }
    let (x0, x1, _) = x;
    let (y0, y1, _) = y;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Rows and offsets stay in `v128`; each scalar `& mask` proves its gather in bounds,
        // so the four loads fuse into `v128.load32_zero`.
        let mask = pixels.len() - 1;
        let row0 = i32x4_shl(y0, w_shift);
        let row1 = i32x4_shl(y1, w_shift);
        let idx00 = tap_array(v128_or(row0, x0));
        let idx10 = tap_array(v128_or(row0, x1));
        let idx01 = tap_array(v128_or(row1, x0));
        let idx11 = tap_array(v128_or(row1, x1));
        let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
        let (mut p00, mut p10, mut p01, mut p11) = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            p00[l] = texel(idx00[l]);
            p10[l] = texel(idx10[l]);
            p01[l] = texel(idx01[l]);
            p11[l] = texel(idx11[l]);
        }
        (p00, p10, p01, p11)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        // Derive the mask from the slice length so every masked gather is provably in bounds.
        let mask = pixels.len() - 1;
        let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
        let (x0, x1) = (tap_array(x0), tap_array(x1));
        let (y0, y1) = (tap_array(y0), tap_array(y1));
        let mut p00 = [0u32; 4];
        let mut p10 = [0u32; 4];
        let mut p01 = [0u32; 4];
        let mut p11 = [0u32; 4];
        for l in 0..4 {
            let r0 = y0[l] << w_shift;
            let r1 = y1[l] << w_shift;
            p00[l] = texel(r0 | x0[l]);
            p10[l] = texel(r0 | x1[l]);
            p01[l] = texel(r1 | x0[l]);
            p11[l] = texel(r1 | x1[l]);
        }
        (p00, p10, p01, p11)
    }
}

/// `blend_quad` over a POT texel slice: every tap is `(row | x) & (pixels.len() - 1)`.
#[inline(always)]
fn blend_quad_masked(pixels: &[[u8; 4]], w_shift: u32, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = masked_taps(pixels, w_shift, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `blend_quad_masked` writing quad `q` straight into `out`, so callers keep no color array.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_quad_masked_into(
    out: &mut [Lane16; 4],
    q: usize,
    pixels: &[[u8; 4]],
    w_shift: u32,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
    let (p00, p10, p01, p11) = masked_taps(pixels, w_shift, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// Gathers the four tap words of one quad at `row * w + col`, for the NPOT kernels.
#[inline(always)]
fn row_taps(
    pixels: &[[u8; 4]],
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    // Callers slice the exact non-empty `w * h` texels, so every tap is inside the level.
    // Clamping to the last index gives LLVM a local bound proof without a zero-fill branch.
    let last = pixels.len() - 1;
    let texel = |index: usize| u32::from_le_bytes(pixels[index.min(last)]);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (idx00, idx10, idx01, idx11) = {
        // Rows and offsets stay in `v128`, mirroring `masked_taps`: two multiplies and two
        // adds replace 16 scalar `y * w` products per quad.
        let ws = i32x4_splat(w as i32);
        let row0 = i32x4_mul(y.0, ws);
        let row1 = i32x4_mul(y.1, ws);
        (
            i32x4_add(row0, x.0),
            i32x4_add(row0, x.1),
            i32x4_add(row1, x.0),
            i32x4_add(row1, x.1),
        )
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let (idx00, idx10, idx01, idx11) = {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let mk = |xs: [usize; 4], ys: [usize; 4]| {
            tap4_from_array(core::array::from_fn(|l| ys[l] * w + xs[l]))
        };
        (mk(x0, y0), mk(x1, y0), mk(x0, y1), mk(x1, y1))
    };
    let (mut p00, mut p10, mut p01, mut p11) = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
    macro_rules! lane {
        ($l:literal) => {{
            p00[$l] = texel(tap_lane::<$l>(idx00));
            p10[$l] = texel(tap_lane::<$l>(idx10));
            p01[$l] = texel(tap_lane::<$l>(idx01));
            p11[$l] = texel(tap_lane::<$l>(idx11));
        }};
    }
    lane!(0);
    lane!(1);
    lane!(2);
    lane!(3);
    (p00, p10, p01, p11)
}

/// `blend_quad` on the fixed-point TMU kernel, over row-major (NPOT) taps.
#[inline(always)]
fn blend_quad_npot(pixels: &[[u8; 4]], w: usize, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = row_taps(pixels, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `blend_quad_npot` writing quad `q` straight into `out`, so callers keep no color array.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_quad_npot_into(
    out: &mut [Lane16; 4],
    q: usize,
    pixels: &[[u8; 4]],
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = row_taps(pixels, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// Fixed-point bilinear weights in `0..=256`, one per lane, in the target's vector form.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
type Weight4 = v128;
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
type Weight4 = [i32; 4];

/// Rounds four bilinear fractions to the `0..=256` fixed-point weights of the TMU formula.
/// `f` is a `QuadAxis` fraction in `[0, 1]`, so `f * 256 + 0.5` is in `0.5..=256.5` and the
/// bounded trunc is exact; the scalar fallback saturates the cast identically for any input.
#[inline(always)]
fn fixed_weights4(f: Lane4) -> Weight4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let scaled = f.mul_add(Lane4::splat_f32(256.0), Lane4::splat_f32(0.5));
        crate::math::trunc_i32_bounded_v128(scaled.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut out = [0i32; 4];
        for l in 0..4 {
            out[l] = (f32::from_bits(f.0[l]) * 256.0 + 0.5) as i32;
        }
        out
    }
}

/// Hardware-TMU bilinear blend of four RGBA8 pixels, two at a time, from vector corner words.
/// `wx1`/`wy1` are `0..=256` fixed-point weights per lane, so `wx0 = 256 - wx1`. Both
/// lerps are exact integers below `255 * 65536 < 2^24`, so the `f32` result is exact.
/// Returns channel-major integer lanes before the caller's `INV_255_65536` scale.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn bilerp_rgba8_quad_v(
    c00: v128,
    c10: v128,
    c01: v128,
    c11: v128,
    wx1: Weight4,
    wy1: Weight4,
) -> [v128; 4] {
    // Duplicate each 16-bit weight into both halves, then broadcast 32-bit pairs; this
    // replaces two byte-shuffle masks (each materialized from immediates) with one
    // shift/or and two lane shuffles.
    let wdup = v128_or(wx1, i32x4_shl(wx1, 16));
    let wx01 = i32x4_shuffle::<0, 0, 1, 1>(wdup, wdup);
    // `a*256 + (b-a)*w` wraps to the exact `a*(256-w) + b*w` in `u16`/`i32`, so no 256
    // splat is materialized inside the loop.
    let top01 = i16x8_add(
        i16x8_shl(u16x8_extend_low_u8x16(c00), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_low_u8x16(c10), u16x8_extend_low_u8x16(c00)),
            wx01,
        ),
    );
    let bot01 = i16x8_add(
        i16x8_shl(u16x8_extend_low_u8x16(c01), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_low_u8x16(c11), u16x8_extend_low_u8x16(c01)),
            wx01,
        ),
    );
    let wx23 = i32x4_shuffle::<2, 2, 3, 3>(wdup, wdup);
    let top23 = i16x8_add(
        i16x8_shl(u16x8_extend_high_u8x16(c00), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_high_u8x16(c10), u16x8_extend_high_u8x16(c00)),
            wx23,
        ),
    );
    let bot23 = i16x8_add(
        i16x8_shl(u16x8_extend_high_u8x16(c01), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_high_u8x16(c11), u16x8_extend_high_u8x16(c01)),
            wx23,
        ),
    );
    // The vertical pass takes the low and high `u16` halves as `u32` lane pairs, so one
    // weight vector serves two channels and the lane shuffle lands channel-major.
    let lo_mask = i32x4_splat(0xffff);
    let w01 = i32x4_shuffle::<0, 0, 1, 1>(wy1, wy1);
    let w23 = i32x4_shuffle::<2, 2, 3, 3>(wy1, wy1);
    let blend = |top: v128, bot: v128, w: v128| {
        i32x4_add(i32x4_shl(top, 8), i32x4_mul(i32x4_sub(bot, top), w))
    };
    let r01_lo = blend(v128_and(top01, lo_mask), v128_and(bot01, lo_mask), w01);
    let r01_hi = blend(u32x4_shr(top01, 16), u32x4_shr(bot01, 16), w01);
    let r23_lo = blend(v128_and(top23, lo_mask), v128_and(bot23, lo_mask), w23);
    let r23_hi = blend(u32x4_shr(top23, 16), u32x4_shr(bot23, 16), w23);
    [
        i32x4_shuffle::<0, 2, 4, 6>(r01_lo, r23_lo),
        i32x4_shuffle::<0, 2, 4, 6>(r01_hi, r23_hi),
        i32x4_shuffle::<1, 3, 5, 7>(r01_lo, r23_lo),
        i32x4_shuffle::<1, 3, 5, 7>(r01_hi, r23_hi),
    ]
}

/// Hardware-TMU bilinear blend of four RGBA8 pixels from array corner words.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn bilerp_rgba8_quad_i32(
    p00: [u32; 4],
    p10: [u32; 4],
    p01: [u32; 4],
    p11: [u32; 4],
    wx1: Weight4,
    wy1: Weight4,
) -> [v128; 4] {
    let c00 = u32x4(p00[0], p00[1], p00[2], p00[3]);
    let c10 = u32x4(p10[0], p10[1], p10[2], p10[3]);
    let c01 = u32x4(p01[0], p01[1], p01[2], p01[3]);
    let c11 = u32x4(p11[0], p11[1], p11[2], p11[3]);
    bilerp_rgba8_quad_v(c00, c10, c01, c11, wx1, wy1)
}

/// Float view of [`bilerp_rgba8_quad_i32`]; every channel is exact below `2^24`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn bilerp_rgba8_quad(
    p00: [u32; 4],
    p10: [u32; 4],
    p01: [u32; 4],
    p11: [u32; 4],
    wx1: Weight4,
    wy1: Weight4,
) -> [Lane4; 4] {
    let ch = bilerp_rgba8_quad_i32(p00, p10, p01, p11, wx1, wy1);
    [
        Lane4(f32x4_convert_i32x4(ch[0])),
        Lane4(f32x4_convert_i32x4(ch[1])),
        Lane4(f32x4_convert_i32x4(ch[2])),
        Lane4(f32x4_convert_i32x4(ch[3])),
    ]
}

/// Rounds one fixed-point bilerp channel to its 8-bit code, matching the float pack
/// bit for bit: `(i + 32768) >> 16`, plus the float rounding tie at remainder `0xffff`
/// for quotients `>= 129`, where `i * INV_255_65536 * 255 + 0.5` rounds up. `i` is in
/// `0..=0xff0000`, so the signed shift and compare equal the logical ones and stay 1 op.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn round_bilerp_channel_v128(i: v128, bias: v128, big_limit: v128) -> v128 {
    let t = i32x4_add(i, bias);
    let q = i32x4_shr(t, 16);
    let tie = i32x4_eq(v128_and(t, i32x4_splat(0xffff)), i32x4_splat(0xffff));
    let big = i32x4_gt(q, big_limit);
    i32x4_sub(q, v128_and(tie, big))
}

/// Packs four channel-major bilerp quads to one interleaved RGBA8 vector, then ORs the
/// alpha byte mask into every pixel. Rounded channels are already `0..=255`, so shifts and
/// ORs interleave them without saturation narrows or a shuffle mask.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_bilerp_quad_i32(ch: [v128; 4], alpha_mask: v128) -> v128 {
    let bias = i32x4_splat(32768);
    let big_limit = i32x4_shr(bias, 8);
    let r = round_bilerp_channel_v128(ch[0], bias, big_limit);
    let g = round_bilerp_channel_v128(ch[1], bias, big_limit);
    let b = round_bilerp_channel_v128(ch[2], bias, big_limit);
    let a = round_bilerp_channel_v128(ch[3], bias, big_limit);
    let rg = v128_or(r, i32x4_shl(g, 8));
    let ba = v128_or(i32x4_shl(b, 16), i32x4_shl(a, 24));
    v128_or(v128_or(rg, ba), alpha_mask)
}

/// Host replay of [`bilerp_rgba8_quad`]: the same integer arithmetic, lane by lane.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn bilerp_rgba8_quad(
    p00: [u32; 4],
    p10: [u32; 4],
    p01: [u32; 4],
    p11: [u32; 4],
    wx1: Weight4,
    wy1: Weight4,
) -> [Lane4; 4] {
    let pixel = |l: usize| {
        let (wx1, wy1) = (wx1[l] as u32, wy1[l] as u32);
        let (wx0, wy0) = (256 - wx1, 256 - wy1);
        let channel = |shift: u32| {
            let texel = |p: u32| (p >> shift) & 0xff;
            let top = texel(p00[l]) * wx0 + texel(p10[l]) * wx1;
            let bot = texel(p01[l]) * wx0 + texel(p11[l]) * wx1;
            (top * wy0 + bot * wy1) as f32
        };
        Lane4::from_f32s(channel(0), channel(8), channel(16), channel(24))
    };
    Lane4::transpose4([pixel(0), pixel(1), pixel(2), pixel(3)])
}

/// Host replay of [`round_bilerp_channel_v128`]: the same integer rounding rule.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn round_bilerp_channel_i32(i: i32) -> u8 {
    let t = i + 32768;
    let mut q = t >> 16;
    if (t & 0xffff) == 0xffff && q >= 129 {
        q += 1;
    }
    q as u8
}

/// Scalar reference for the quad kernel; tests compare the two bit for bit.
#[cfg(test)]
#[inline(always)]
fn bilerp_rgba8_lane(p00: u32, p10: u32, p01: u32, p11: u32, wx1: i16, wy1: i16) -> Lane4 {
    let (wx0, wx1) = ((256 - wx1) as u32, wx1 as u32);
    let (wy0, wy1) = ((256 - wy1) as u32, wy1 as u32);
    let channel = |shift: u32| {
        let texel = |p: u32| (p >> shift) & 0xff;
        let top = texel(p00) * wx0 + texel(p10) * wx1;
        let bot = texel(p01) * wx0 + texel(p11) * wx1;
        (top * wy0 + bot * wy1) as f32
    };
    Lane4::from_f32s(channel(0), channel(8), channel(16), channel(24))
}

/// One POT RGBA8 level's pixels, dimensions, and resolved fast wraps.
#[derive(Clone, Copy)]
struct PotLevel<'a> {
    pixels: &'a [[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
}

impl PotLevel<'_> {
    /// One quad's linear color from this level, on the leaf kernel the 4-quad batch uses.
    #[inline(always)]
    fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_linear_pot_quad(self.pixels, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    /// `linear` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        sample_u8_linear_pot_quad_into(
            self.pixels,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    /// One quad's nearest color, on the exact-wrap kernel the single-quad path uses.
    #[inline(always)]
    fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_nearest_quad(
            self.pixels,
            self.w as usize,
            self.ws.axis(),
            self.wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match filter {
            FilterMode::Linear => self.linear(u, v),
            FilterMode::Nearest => self.nearest(u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    fn color_into(&self, filter: FilterMode, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        match filter {
            FilterMode::Linear => self.linear_into(u, v, out, q),
            FilterMode::Nearest => write_quad_into(out, q, self.nearest(u, v)),
        }
    }
}

/// One level's POT RGBA8 pixels with the fast-wrap taps both kernels need.
#[inline(always)]
fn pot_u8_linear<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<PotLevel<'a>> {
    let (w, h) = (level.width, level.height);
    if !w.is_power_of_two() || !h.is_power_of_two() {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let ws = fast_wrap(w, state.wrap_s)?;
    let wt = fast_wrap(h, state.wrap_t)?;
    Some(PotLevel {
        pixels: bytes.as_chunks::<4>().0,
        w,
        h,
        ws,
        wt,
    })
}

/// One non-power-of-two RGBA8 level's pixels with the wrap rules the NPOT kernels need.
#[derive(Clone, Copy)]
struct NpotLevel<'a> {
    pixels: &'a [[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
}

impl NpotLevel<'_> {
    /// One quad's linear color from this level, on the leaf kernel the 4-quad batch uses.
    #[inline(always)]
    fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_linear_npot_quad(self.pixels, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    /// `linear` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        sample_u8_linear_npot_quad_into(
            self.pixels,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    /// One quad's nearest color, on the exact-wrap kernel the single-quad path uses.
    #[inline(always)]
    fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_nearest_quad(
            self.pixels,
            self.w as usize,
            self.ws,
            self.wt,
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match filter {
            FilterMode::Linear => self.linear(u, v),
            FilterMode::Nearest => self.nearest(u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    fn color_into(&self, filter: FilterMode, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        match filter {
            FilterMode::Linear => self.linear_into(u, v, out, q),
            FilterMode::Nearest => write_quad_into(out, q, self.nearest(u, v)),
        }
    }
}

/// One non-POT level's RGBA8 pixels with the wrap rules both NPOT kernels need.
#[inline(always)]
fn npot_u8_linear<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<NpotLevel<'a>> {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 || (w.is_power_of_two() && h.is_power_of_two()) {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let pixels = bytes.as_chunks::<4>().0;
    if pixels.len() < (w as usize).saturating_mul(h as usize) {
        return None;
    }
    Some(NpotLevel {
        pixels,
        w,
        h,
        ws: axis_wrap(w, state.wrap_s),
        wt: axis_wrap(h, state.wrap_t),
    })
}

/// Which gather a 4-quad kernel uses: POT shift/mask, or row-major NPOT.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GatherKind {
    Pot,
    Npot,
}

/// Resolves `levels[idx]` into `out` for the 4-quad kernels; false when the level does not
/// fit. Outlined so the divergent arm keeps no inlined dispatch in its frame.
#[inline(never)]
fn fast_level_at_into<'a>(
    kind: GatherKind,
    levels: &'a [MipLevel],
    idx: usize,
    state: &SamplerState,
    out: &mut Option<FastLevel<'a>>,
) -> bool {
    let Some(level) = levels.get(idx) else {
        return false;
    };
    match fast_level(kind, level, state) {
        Some(level) => {
            *out = Some(level);
            true
        }
        None => false,
    }
}

/// One level of `kind` resolved for the 4-quad kernels, or `None` when its storage or size
/// does not fit. Packed `Rgb8`/`Rgb565` levels resolve here on the same two gathers.
#[inline(always)]
fn fast_level<'a>(
    kind: GatherKind,
    level: &'a MipLevel,
    state: &SamplerState,
) -> Option<FastLevel<'a>> {
    let u8l = match kind {
        GatherKind::Pot => pot_u8_linear(level, state).map(FastLevel::Pot),
        GatherKind::Npot => npot_u8_linear(level, state).map(FastLevel::Npot),
    };
    let packed = || {
        packed_level(level, state.wrap_s, state.wrap_t)
            .filter(|p| p.kind() == kind)
            .map(FastLevel::Packed)
    };
    u8l.or_else(packed)
}

/// One level on whichever gather fits it, or `None` for sRGB and storage without a kernel.
#[inline(always)]
fn any_fast_level<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<FastLevel<'a>> {
    if level.is_srgb() {
        return None;
    }
    match pot_u8_linear(level, state) {
        Some(pot) => Some(FastLevel::Pot(pot)),
        None => match npot_u8_linear(level, state) {
            Some(npot) => Some(FastLevel::Npot(npot)),
            None => packed_level(level, state.wrap_s, state.wrap_t).map(FastLevel::Packed),
        },
    }
}

/// U8-only sibling of [`any_fast_level`] that carries no packed-level call, so the cube
/// fast-path planner keeps no vectors live across a call; packed levels use the scalar path.
#[inline(always)]
fn any_fast_u8_level<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<FastLevel<'a>> {
    if level.is_srgb() {
        return None;
    }
    match pot_u8_linear(level, state) {
        Some(pot) => Some(FastLevel::Pot(pot)),
        None => npot_u8_linear(level, state).map(FastLevel::Npot),
    }
}

/// A resolved level, dispatching the POT, NPOT and packed gathers behind one API.
#[derive(Clone, Copy)]
enum FastLevel<'a> {
    Pot(PotLevel<'a>),
    Npot(NpotLevel<'a>),
    Packed(PackedLevel<'a>),
}

impl FastLevel<'_> {
    /// Which gather this level uses, for the 16-wide entry points.
    #[inline(always)]
    fn kind(&self) -> GatherKind {
        match self {
            Self::Pot(_) => GatherKind::Pot,
            Self::Npot(_) => GatherKind::Npot,
            Self::Packed(p) => p.kind(),
        }
    }

    /// One level's color for every active quad with `filter`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn quads(&self, filter: FilterMode, u: &Lane16, v: &Lane16, qm: u8, out: &mut [Lane16; 4]) {
        match (self, filter) {
            (Self::Pot(p), FilterMode::Linear) => {
                sample_u8_linear_pot_4quads(p.pixels, p.w, p.h, p.ws, p.wt, u, v, qm, out)
            }
            (Self::Pot(p), FilterMode::Nearest) => {
                sample_u8_nearest_pot_4quads(p.pixels, p.w, p.h, p.ws, p.wt, u, v, qm, out)
            }
            (Self::Npot(n), FilterMode::Linear) => {
                sample_u8_linear_npot_4quads(n.pixels, n.w, n.h, n.ws, n.wt, u, v, qm, out)
            }
            (Self::Npot(n), FilterMode::Nearest) => {
                sample_u8_nearest_npot_4quads(n.pixels, n.w, n.h, n.ws, n.wt, u, v, qm, out)
            }
            (Self::Packed(p), filter) => p.quads(filter, u, v, qm, out),
        }
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match self {
            Self::Pot(p) => p.color(filter, u, v),
            Self::Npot(n) => n.color(filter, u, v),
            Self::Packed(p) => p.color(filter, u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    fn color_into(&self, filter: FilterMode, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        match self {
            Self::Pot(p) => p.color_into(filter, u, v, out, q),
            Self::Npot(n) => n.color_into(filter, u, v, out, q),
            Self::Packed(p) => p.color_into(filter, u, v, out, q),
        }
    }
}

/// One resolved level's quad batch, outlined so callers keep no dispatch in their frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fast_level_quads(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    level.quads(filter, u, v, qm, out);
}

/// One quad's color on a resolved level, outlined so callers keep no dispatch in their frame.
#[inline(never)]
fn fast_level_color(level: &FastLevel<'_>, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
    level.color(filter, u, v)
}

/// One quad's color on a resolved level, writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fast_level_color_into(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    level.color_into(filter, u, v, out, q);
}

/// One quad's color on a resolved level, writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fast_level_color_into_at(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    level.color_into(filter, u.0[q], v.0[q], out, q);
}

/// Blends the high level into quad `q` over the low color already stored in `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_quad_over_out(
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    q: usize,
    f: Lane4,
    out: &mut [Lane16; 4],
) {
    let q = q & 3;
    let a = quad_color(out, q);
    fast_level_color_into(high, filter, u.0[q], v.0[q], out, q);
    write_lerp_into(out, q, a, quad_color(out, q), f);
}

/// Blends the high level into every active quad of an explicit-LOD batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_lod_quads_over_out(
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    low_level: usize,
    state: &SamplerState,
    max_f: f32,
    out: &mut [Lane16; 4],
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let f = lod_quad_frac(lod.0[q], low_level, state, max_f);
        blend_quad_over_out(high, filter, u, v, q, f, out);
    }
}

/// Samples both levels of one `Lane4` quad and blends them straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_quad_two_levels_lane(
    low: &FastLevel<'_>,
    high: &FastLevel<'_>,
    filter: FilterMode,
    uq: Lane4,
    vq: Lane4,
    f: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    let a = fast_level_color(low, filter, uq, vq);
    fast_level_color_into(high, filter, uq, vq, out, q);
    write_lerp_into(out, q, a, quad_color(out, q), f);
}

/// Samples both levels of quad `q` and blends them straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_quad_two_levels(
    low: &FastLevel<'_>,
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    q: usize,
    f: Lane4,
    out: &mut [Lane16; 4],
) {
    let q = q & 3;
    let (uq, vq) = (u.0[q], v.0[q]);
    let a = fast_level_color(low, filter, uq, vq);
    fast_level_color_into(high, filter, uq, vq, out, q);
    write_lerp_into(out, q, a, quad_color(out, q), f);
}

/// One blended quad of [`sample_2d_lod_16_fast_divergent`]: computes the LOD fraction and
/// blends the two resolved levels into `out`, so the group loop keeps no vectors or floats
/// live across the call.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_16_divergent_blend(
    low: &FastLevel<'_>,
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    q: usize,
    low_level: usize,
    state: &SamplerState,
    max: usize,
    out: &mut [Lane16; 4],
) {
    let q = q & 3;
    let f = lod_quad_frac(lod.0[q], low_level, state, max as f32);
    blend_quad_two_levels(low, high, filter, u, v, q, f, out);
}

/// Samples one resolved level of `kind` for every active quad with `filter`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_fast_level_4quads(
    kind: GatherKind,
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(level) = fast_level(kind, level, state) else {
        return false;
    };
    level.quads(filter, u, v, qm, out);
    true
}

/// Row-major tap offsets in the target's tap vector form: `y * w + x` per lane.
#[inline(always)]
fn row_offset_taps(xs: Tap4, ys: Tap4, w: usize) -> Tap4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        i32x4_add(i32x4_mul(ys, i32x4_splat(w as i32)), xs)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        core::array::from_fn(|l| ys[l] * w + xs[l])
    }
}

/// True for the plain clamp/repeat tap rules the float kernels vectorize; mirrored repeat
/// keeps the exact scalar path.
#[inline(always)]
fn plain_float_rule(rule: TapRule) -> bool {
    !matches!(rule.kind, TapKind::PotMirror | TapKind::NpotMirror)
}

/// Nearest taps for one plain clamp/repeat axis, matching `nearest_tap` bit for bit.
#[inline(always)]
fn plain_nearest_taps(rule: TapRule, c: Lane4) -> Option<Tap4> {
    if rule.kind == TapKind::Clamp {
        return Some(clamp_nearest_taps(c, rule.bound));
    }
    let fl = c.mul(Lane4::splat_f32(rule.size() as f32)).floor();
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i = crate::math::trunc_i32_bounded_v128(fl.0);
        match rule.kind {
            TapKind::PotRepeat => Some(v128_and(i, i32x4_splat(rule.bound))),
            TapKind::NpotRepeat => rule.npot_repeat_taps(fl).map(|taps| taps.0),
            _ => None,
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = fl.to_f32s();
        match rule.kind {
            TapKind::PotRepeat => Some(tap4_from_array(core::array::from_fn(|l| {
                ((fs[l] as i32) & rule.bound) as usize
            }))),
            TapKind::NpotRepeat => rule.npot_repeat_taps(fl).map(|taps| taps.0),
            _ => None,
        }
    }
}

/// Bilinear taps for one plain clamp/repeat axis, matching `wrap_coord` bit for bit.
#[inline(always)]
fn plain_fast_taps(rule: TapRule, c: Lane4) -> Option<QuadAxis> {
    let x = c
        .mul(Lane4::splat_f32(rule.size() as f32))
        .sub(Lane4::splat_f32(0.5));
    let fl = x.floor();
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let fr = x.sub(fl);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
        let i1 = i32x4_add(i0, i32x4_splat(1));
        match rule.kind {
            TapKind::PotRepeat => {
                let hi = i32x4_splat(rule.bound);
                Some((v128_and(i0, hi), v128_and(i1, hi), fr))
            }
            TapKind::Clamp => {
                let lo = i32x4_splat(0);
                let hi = i32x4_splat(rule.bound);
                Some((
                    i32x4_min(i32x4_max(i0, lo), hi),
                    i32x4_min(i32x4_max(i1, lo), hi),
                    fr,
                ))
            }
            TapKind::NpotRepeat => {
                let (t0, t1) = rule.npot_repeat_taps(fl)?;
                Some((t0, t1, fr))
            }
            _ => None,
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = fl.to_f32s();
        match rule.kind {
            TapKind::PotRepeat => {
                let taps: [(usize, usize); 4] = core::array::from_fn(|l| {
                    let i = fs[l] as i32;
                    (
                        ((i & rule.bound) as usize),
                        ((i.wrapping_add(1) & rule.bound) as usize),
                    )
                });
                Some((
                    tap4_from_array(core::array::from_fn(|l| taps[l].0)),
                    tap4_from_array(core::array::from_fn(|l| taps[l].1)),
                    fr,
                ))
            }
            TapKind::Clamp => {
                let taps: [(usize, usize); 4] = core::array::from_fn(|l| {
                    let i = fs[l] as i32;
                    (
                        i.clamp(0, rule.bound) as usize,
                        i.wrapping_add(1).clamp(0, rule.bound) as usize,
                    )
                });
                Some((
                    tap4_from_array(core::array::from_fn(|l| taps[l].0)),
                    tap4_from_array(core::array::from_fn(|l| taps[l].1)),
                    fr,
                ))
            }
            TapKind::NpotRepeat => {
                let (t0, t1) = rule.npot_repeat_taps(fl)?;
                Some((t0, t1, fr))
            }
            _ => None,
        }
    }
}

/// Reads one RGBA f32 texel at an index clamped to the non-empty slice.
#[inline(always)]
fn f32_texel_at(pixels: &[[f32; 4]], index: usize, last: usize) -> Lane4 {
    let px = pixels[index.min(last)];
    Lane4::from_f32s(px[0], px[1], px[2], px[3])
}

/// One F32 quad's nearest texels transposed into channel-major lanes.
#[inline(always)]
fn f32_nearest_quad_at(pixels: &[[f32; 4]], idx: Tap4, last: usize) -> [Lane4; 4] {
    Lane4::transpose4([
        f32_texel_at(pixels, tap_lane::<0>(idx), last),
        f32_texel_at(pixels, tap_lane::<1>(idx), last),
        f32_texel_at(pixels, tap_lane::<2>(idx), last),
        f32_texel_at(pixels, tap_lane::<3>(idx), last),
    ])
}

/// One F32 quad's bilinear texels in channel-major lanes, matching the scalar bilerp order.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn f32_linear_quad_at(
    pixels: &[[f32; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
) -> [Lane4; 4] {
    let (a, b) = (tap_array(p00), tap_array(p10));
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut tops = [Lane4::zero(); 4];
    for l in 0..4 {
        let c00 = f32_texel_at(pixels, a[l], last);
        let c10 = f32_texel_at(pixels, b[l], last);
        tops[l] = c00.add(c10.sub(c00).mul(Lane4::splat_f32(fxs[l])));
    }
    let (c, d) = (tap_array(p01), tap_array(p11));
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        let c01 = f32_texel_at(pixels, c[l], last);
        let c11 = f32_texel_at(pixels, d[l], last);
        let bot = c01.add(c11.sub(c01).mul(Lane4::splat_f32(fxs[l])));
        let top = tops[l];
        lanes[l] = top.add(bot.sub(top).mul(Lane4::splat_f32(fys[l])));
    }
    Lane4::transpose4(lanes)
}

/// Nearest F32 quads on a plain wrap: transpose each quad's texels into channel lanes.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f32_nearest_4quads(
    pixels: &[[f32; 4]],
    last: usize,
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (
            plain_nearest_taps(rs, u.0[q]),
            plain_nearest_taps(rt, v.0[q]),
        ) else {
            return false;
        };
        let quad = f32_nearest_quad_at(pixels, row_offset_taps(xs, ys, w), last);
        write_quad_into(out, q, quad);
    }
    true
}

/// Linear F32 quads on a plain wrap: gather each lane's four corners, bilerp and transpose.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f32_linear_4quads(
    pixels: &[[f32; 4]],
    last: usize,
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (plain_fast_taps(rs, u.0[q]), plain_fast_taps(rt, v.0[q])) else {
            return false;
        };
        let p00 = row_offset_taps(x.0, y.0, w);
        let p10 = row_offset_taps(x.1, y.0, w);
        let p01 = row_offset_taps(x.0, y.1, w);
        let p11 = row_offset_taps(x.1, y.1, w);
        let quad = f32_linear_quad_at(pixels, p00, p10, p01, p11, x.2, y.2, last);
        write_quad_into(out, q, quad);
    }
    true
}

/// Runtime-indexed filter table so `wasm-opt -O3` keeps both F32 quad kernels outlined.
type F32QuadFn =
    fn(&[[f32; 4]], usize, usize, TapRule, TapRule, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

const F32_QUADS: [F32QuadFn; 2] = [sample_f32_nearest_4quads, sample_f32_linear_4quads];

/// Samples one F32 level for every active quad with `filter`; false when the level is not F32
/// storage or an axis needs the exact scalar wrap. Plain clamp/repeat wraps gather four
/// texels per lane into a transpose, matching the scalar bilerp bit for bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f32_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return false;
    }
    let TexelData::F32(data) = &level.data else {
        return false;
    };
    let pixels = data.as_chunks::<4>().0;
    let count = (w as usize).saturating_mul(h as usize);
    // One length check for the whole batch; every tap below is inside `0..count`.
    if count == 0 || pixels.len() != count {
        return false;
    }
    let rs = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let rt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        return false;
    }
    let idx = usize::from(filter == FilterMode::Linear);
    F32_QUADS[idx](pixels, count - 1, w as usize, rs, rt, u, v, qm, out)
}

/// Gathers four compact depth texels at tap offsets, clamping to the non-empty slice.
#[inline(always)]
fn depth_gather(depth: &[f32], taps: Tap4, last: usize) -> Lane4 {
    Lane4::from_f32s(
        depth[tap_lane::<0>(taps).min(last)],
        depth[tap_lane::<1>(taps).min(last)],
        depth[tap_lane::<2>(taps).min(last)],
        depth[tap_lane::<3>(taps).min(last)],
    )
}

/// Nearest compact-depth quads on a plain wrap, repeating depth into rgb with alpha 1.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_depth_nearest_4quads(
    depth: &[f32],
    last: usize,
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let one = Lane4::splat_f32(1.0);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (
            plain_nearest_taps(rs, u.0[q]),
            plain_nearest_taps(rt, v.0[q]),
        ) else {
            return false;
        };
        let value = depth_gather(depth, row_offset_taps(xs, ys, w), last);
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = one;
    }
    true
}

/// Linear compact-depth quads on a plain wrap, matching the scalar bilerp bit for bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_depth_linear_4quads(
    depth: &[f32],
    last: usize,
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let one = Lane4::splat_f32(1.0);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (plain_fast_taps(rs, u.0[q]), plain_fast_taps(rt, v.0[q])) else {
            return false;
        };
        let d00 = depth_gather(depth, row_offset_taps(x.0, y.0, w), last);
        let d10 = depth_gather(depth, row_offset_taps(x.1, y.0, w), last);
        let d01 = depth_gather(depth, row_offset_taps(x.0, y.1, w), last);
        let d11 = depth_gather(depth, row_offset_taps(x.1, y.1, w), last);
        let top = d00.add(d10.sub(d00).mul(x.2));
        let bot = d01.add(d11.sub(d01).mul(x.2));
        let value = top.add(bot.sub(top).mul(y.2));
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = one;
    }
    true
}

/// Nearest compact-depth quads on a `CLAMP_TO_EDGE` pair.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_depth_nearest_clamp_4quads(
    depth: &[f32],
    last: usize,
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let one = Lane4::splat_f32(1.0);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let xs = clamp_nearest_taps(u.0[q], w_max);
        let ys = clamp_nearest_taps(v.0[q], h_max);
        let value = depth_gather(depth, row_offset_taps(xs, ys, w), last);
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = one;
    }
}

/// Linear compact-depth quads on a `CLAMP_TO_EDGE` pair.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_depth_linear_clamp_4quads(
    depth: &[f32],
    last: usize,
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let one = Lane4::splat_f32(1.0);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let x = clamp_linear_taps(u.0[q], w_max);
        let y = clamp_linear_taps(v.0[q], h_max);
        let d00 = depth_gather(depth, row_offset_taps(x.0, y.0, w), last);
        let d10 = depth_gather(depth, row_offset_taps(x.1, y.0, w), last);
        let top = d00.add(d10.sub(d00).mul(x.2));
        let d01 = depth_gather(depth, row_offset_taps(x.0, y.1, w), last);
        let d11 = depth_gather(depth, row_offset_taps(x.1, y.1, w), last);
        let bot = d01.add(d11.sub(d01).mul(x.2));
        let value = top.add(bot.sub(top).mul(y.2));
        // The scalar reference lerps the constant alpha, so a NaN fraction stays NaN.
        let alpha = one.add(one.sub(one).mul(x.2));
        let alpha = alpha.add(alpha.sub(alpha).mul(y.2));
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = alpha;
    }
}

/// Runtime-indexed filter table so `wasm-opt -O3` keeps both depth quad kernels outlined.
type DepthQuadFn =
    fn(&[f32], usize, usize, TapRule, TapRule, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

const DEPTH_QUADS: [DepthQuadFn; 2] = [sample_depth_nearest_4quads, sample_depth_linear_4quads];

/// Runtime-indexed filter table for the clamp-specialized depth quad kernels.
type DepthClampQuadFn = fn(&[f32], usize, usize, i32, i32, &Lane16, &Lane16, u8, &mut [Lane16; 4]);

const DEPTH_CLAMP_QUADS: [DepthClampQuadFn; 2] = [
    sample_depth_nearest_clamp_4quads,
    sample_depth_linear_clamp_4quads,
];

/// Samples one compact depth level for every active quad with `filter`; false when the level
/// is not depth storage or an axis needs the exact scalar wrap. Depth repeats into rgb with
/// alpha 1, matching `read_texel_fmt` bit for bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_depth_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return false;
    }
    let TexelData::Depth(data) = &level.data else {
        return false;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || data.len() < count {
        return false;
    }
    let depth = &data[..count];
    let idx = usize::from(filter == FilterMode::Linear);
    if state.wrap_s == WrapMode::ClampToEdge && state.wrap_t == WrapMode::ClampToEdge {
        DEPTH_CLAMP_QUADS[idx](
            depth,
            count - 1,
            w as usize,
            (w - 1) as i32,
            (h - 1) as i32,
            u,
            v,
            qm,
            out,
        );
        return true;
    }
    let rs = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let rt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        return false;
    }
    DEPTH_QUADS[idx](depth, count - 1, w as usize, rs, rt, u, v, qm, out)
}

/// One Rgba16F level's pixels with the taps and gather its 4-quad kernel needs.
#[derive(Clone, Copy)]
struct F16Level<'a> {
    pixels: &'a [[u16; 4]],
    w: u32,
    h: u32,
    pot: bool,
    ws: AxisWrap,
    wt: AxisWrap,
}

/// One Rgba16F level's pixels with the tap rules, or `None` for other storage or empty levels.
#[inline(always)]
fn f16_level<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<F16Level<'a>> {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 || level.format != TexFormat::Rgba16F || level.is_srgb() {
        return None;
    }
    let TexelData::F16(data) = &level.data else {
        return None;
    };
    let pixels = data.as_chunks::<4>().0;
    if pixels.len() < (w as usize).saturating_mul(h as usize) {
        return None;
    }
    Some(F16Level {
        pixels,
        w,
        h,
        pot: w.is_power_of_two() && h.is_power_of_two(),
        ws: axis_wrap(w, state.wrap_s),
        wt: axis_wrap(h, state.wrap_t),
    })
}

/// Reads one RGBA16F texel at an index inside the level, zero when the slice is shorter.
#[inline(always)]
fn f16_lane_at(pixels: &[[u16; 4]], index: usize, last: usize) -> Lane4 {
    // Valid taps are already inside `0..=last`; the clamp keeps the lookup on the fast path.
    match pixels.get(index.min(last)) {
        Some(px) => f16_to_f32_x4(*px),
        None => Lane4::zero(),
    }
}

/// Writes one linear RGBA16F quad into `out[q]` on the plain fast path, ANDing each
/// texel's validity into `acc` so the caller checks it once for the whole batch.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_plain_quad_acc(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    acc: v128,
    out: &mut [Lane16; 4],
    q: usize,
) -> v128 {
    let mut acc = acc;
    let (a, b, c, d) = (
        tap_array(p00),
        tap_array(p10),
        tap_array(p01),
        tap_array(p11),
    );
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        let (c00, a1) = f16_plain_texel_at(pixels, a[l], last, acc);
        let (c10, a2) = f16_plain_texel_at(pixels, b[l], last, a1);
        let top = c00.add(c10.sub(c00).mul(Lane4::splat_f32(fxs[l])));
        let (c01, a3) = f16_plain_texel_at(pixels, c[l], last, a2);
        let (c11, a4) = f16_plain_texel_at(pixels, d[l], last, a3);
        acc = a4;
        let bot = c01.add(c11.sub(c01).mul(Lane4::splat_f32(fxs[l])));
        lanes[l] = top.add(bot.sub(top).mul(Lane4::splat_f32(fys[l])));
    }
    write_quad_into(out, q, Lane4::transpose4(lanes));
    acc
}

/// Writes one linear RGBA16F quad into `out[q]` on the plain fast path; false when any
/// lane needs the general decode.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_plain_quad(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if last >= pixels.len() {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return true;
    }
    let acc = sample_f16_linear_plain_quad_acc(
        pixels,
        p00,
        p10,
        p01,
        p11,
        fx,
        fy,
        last,
        i32x4_splat(-1),
        out,
        q,
    );
    i8x16_bitmask(acc) == 0xffff
}

/// Texel offsets of one RGBA16F quad, kept in the target's tap vector form.
#[inline(always)]
fn f16_offsets(pot: bool, xs: Tap4, ys: Tap4, shift: u32, w: usize, last: usize) -> Tap4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if pot {
            v128_and(v128_or(i32x4_shl(ys, shift), xs), i32x4_splat(last as i32))
        } else {
            i32x4_add(i32x4_mul(ys, i32x4_splat(w as i32)), xs)
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if pot {
            nearest_offsets(xs, ys, shift, last)
        } else {
            core::array::from_fn(|l| ys[l] * w + xs[l])
        }
    }
}

/// Writes one nearest RGBA16F quad transposed into `out`, from tap offsets in vector form.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_nearest_quad_into(
    pixels: &[[u16; 4]],
    idx: Tap4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if last >= pixels.len() {
        return;
    }
    let lanes = [
        f16_lane_at(pixels, tap_lane::<0>(idx), last),
        f16_lane_at(pixels, tap_lane::<1>(idx), last),
        f16_lane_at(pixels, tap_lane::<2>(idx), last),
        f16_lane_at(pixels, tap_lane::<3>(idx), last),
    ];
    let quad = Lane4::transpose4(lanes);
    out[0].0[q] = quad[0];
    out[1].0[q] = quad[1];
    out[2].0[q] = quad[2];
    out[3].0[q] = quad[3];
}

/// One RGBA16F linear lane: decode four corner texels and bilerp them in `Lane4`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_lane(
    pixels: &[[u16; 4]],
    p00: usize,
    p10: usize,
    p01: usize,
    p11: usize,
    fx: f32,
    fy: f32,
    last: usize,
) -> Lane4 {
    if last >= pixels.len() {
        return Lane4::zero();
    }
    let texel = |index: usize| f16_lane_at(pixels, index, last);
    let c00 = texel(p00);
    let c10 = texel(p10);
    let top = c00.add(c10.sub(c00).mul(Lane4::splat_f32(fx)));
    let c01 = texel(p01);
    let c11 = texel(p11);
    let bot = c01.add(c11.sub(c01).mul(Lane4::splat_f32(fx)));
    top.add(bot.sub(top).mul(Lane4::splat_f32(fy)))
}

/// Writes one linear RGBA16F quad transposed into `out`, from tap offsets in vector form.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_quad_lanes(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (a, b, c, d) = (
        tap_array(p00),
        tap_array(p10),
        tap_array(p01),
        tap_array(p11),
    );
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        lanes[l] = sample_f16_linear_lane(pixels, a[l], b[l], c[l], d[l], fxs[l], fys[l], last);
    }
    let quad = Lane4::transpose4(lanes);
    out[0].0[q] = quad[0];
    out[1].0[q] = quad[1];
    out[2].0[q] = quad[2];
    out[3].0[q] = quad[3];
}

/// Outlined wrapper around [`sample_f16_linear_quad_lanes`] for the general level path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_quad_into(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) {
    sample_f16_linear_quad_lanes(pixels, p00, p10, p01, p11, fx, fy, last, out, q);
}

/// Bilinear taps for a plain POT repeat/clamp pair with the wrap kinds chosen at runtime,
/// using separate multiply and subtract so the fractions match scalar `wrap_coord` bit for bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fast_taps_plain_pair(
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let x = u.mul(Lane4::splat_f32((x_bound + 1) as f32)).sub(half);
    let y = v.mul(Lane4::splat_f32((y_bound + 1) as f32)).sub(half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Row-hoisted plain Rgba16F batch for constant-V strips: resolves the V taps once and
/// reuses decoded columns when adjacent pixels share a texel column.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_plain_rows_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    _qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    if pixels.is_empty() {
        return false;
    }
    let last = pixels.len() - 1;
    let half = Lane4::splat_f32(0.5);
    let limit = Lane4::splat_f32(1e9);
    let y = v.0[0].mul(Lane4::splat_f32((y_bound + 1) as f32)).sub(half);
    let fly = y.floor();
    if !fly.abs().lt(limit).mask_all() {
        return false;
    }
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    let fy = y.sub(fly);
    let (r0t, r1t) = (tap_lane::<0>(y0) * w, tap_lane::<0>(y1) * w);
    let (r0b, r1b) = (tap_lane::<2>(y0) * w, tap_lane::<2>(y1) * w);
    let rows_same = r0t == r0b && r1t == r1b;
    let (fy_top, fy_bot) = (splat_lane4(fy, 0), splat_lane4(fy, 2));
    let x_size = Lane4::splat_f32((x_bound + 1) as f32);
    let mut cached_x = usize::MAX;
    let (mut cache0, mut cache1, mut cache2, mut cache3) =
        (Lane4::zero(), Lane4::zero(), Lane4::zero(), Lane4::zero());
    let mut acc = i32x4_splat(-1);
    macro_rules! decode_col {
        ($cx:expr) => {{
            let cx = $cx;
            let (c0, a1) = f16_plain_texel_at(pixels, r0t + cx, last, acc);
            let (c1, a2) = f16_plain_texel_at(pixels, r1t + cx, last, a1);
            let (c2, c3, a3) = if rows_same {
                (c0, c1, a2)
            } else {
                let (c2, a3) = f16_plain_texel_at(pixels, r0b + cx, last, a2);
                let (c3, a4) = f16_plain_texel_at(pixels, r1b + cx, last, a3);
                (c2, c3, a4)
            };
            acc = a3;
            (c0, c1, c2, c3)
        }};
    }
    macro_rules! get_col {
        ($cx:expr) => {{
            let cx = $cx;
            if cx == cached_x {
                (cache0, cache1, cache2, cache3)
            } else {
                let c = decode_col!(cx);
                cached_x = cx;
                cache0 = c.0;
                cache1 = c.1;
                cache2 = c.2;
                cache3 = c.3;
                c
            }
        }};
    }
    for q in 0..4 {
        let x = u.0[q].mul(x_size).sub(half);
        let flx = x.floor();
        if !flx.abs().lt(limit).mask_all() {
            return false;
        }
        let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
        if !x_pairs_uniform(x0, x1) {
            return false;
        }
        let fx = x.sub(flx);
        let (xa_l, xb_l) = (tap_lane::<0>(x0), tap_lane::<0>(x1));
        let (a0, a1, a2, a3) = get_col!(xa_l);
        let (b0, b1, b2, b3) = get_col!(xb_l);
        let p0 = blend_rgba_splat(a0, b0, a1, b1, splat_lane4(fx, 0), fy_top);
        let p2 = blend_rgba_splat(a2, b2, a3, b3, splat_lane4(fx, 2), fy_bot);
        let (xa_r, xb_r) = (tap_lane::<1>(x0), tap_lane::<1>(x1));
        let (c0, c1, c2, c3) = get_col!(xa_r);
        let (d0, d1, d2, d3) = get_col!(xb_r);
        let p1 = blend_rgba_splat(c0, d0, c1, d1, splat_lane4(fx, 1), fy_top);
        let p3 = blend_rgba_splat(c2, d2, c3, d3, splat_lane4(fx, 3), fy_bot);
        write_quad_into(out, q, Lane4::transpose4([p0, p1, p2, p3]));
    }
    i8x16_bitmask(acc) == 0xffff
}

/// Row-hoisted plain Rgba16F batch for VRS strips where all 16 lanes share one V: resolves
/// the Y taps once and caches decoded texel columns across each quad's four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_plain_vrs_row_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    _qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    if pixels.is_empty() {
        return false;
    }
    let last = pixels.len() - 1;
    let half = Lane4::splat_f32(0.5);
    let limit = Lane4::splat_f32(1e9);
    let y = v.0[0].mul(Lane4::splat_f32((y_bound + 1) as f32)).sub(half);
    let fly = y.floor();
    if !fly.abs().lt(limit).mask_all() {
        return false;
    }
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    let fy = y.sub(fly);
    let fy_splat = splat_lane4(fy, 0);
    let (r0, r1) = (tap_lane::<0>(y0) * w, tap_lane::<0>(y1) * w);
    let x_size = Lane4::splat_f32((x_bound + 1) as f32);
    let mut cached_x = usize::MAX;
    let (mut cache0, mut cache1) = (Lane4::zero(), Lane4::zero());
    let mut acc = i32x4_splat(-1);
    macro_rules! col_at {
        ($cx:expr) => {{
            let cx = $cx;
            if cx == cached_x {
                (cache0, cache1)
            } else {
                let (c0, a1) = f16_plain_texel_at(pixels, r0 + cx, last, acc);
                let (c1, a2) = f16_plain_texel_at(pixels, r1 + cx, last, a1);
                acc = a2;
                cached_x = cx;
                cache0 = c0;
                cache1 = c1;
                (c0, c1)
            }
        }};
    }
    for q in 0..4 {
        let x = u.0[q].mul(x_size).sub(half);
        let flx = x.floor();
        if !flx.abs().lt(limit).mask_all() {
            return false;
        }
        let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
        let fx = x.sub(flx);
        let (xa, xb) = (tap_array(x0), tap_array(x1));
        let fxs = fx.to_f32s();
        let mut lanes = [Lane4::zero(); 4];
        for l in 0..4 {
            let (c00, c01) = col_at!(xa[l]);
            let (c10, c11) = col_at!(xb[l]);
            let fx_l = Lane4::splat_f32(fxs[l]);
            let top = c00.add(c10.sub(c00).mul(fx_l));
            let bot = c01.add(c11.sub(c01).mul(fx_l));
            lanes[l] = top.add(bot.sub(top).mul(fy_splat));
        }
        write_quad_into(out, q, Lane4::transpose4(lanes));
    }
    i8x16_bitmask(acc) == 0xffff
}

/// Linear Rgba16F plain POT batch without the shared-row shortcut; false lets the caller
/// retry with the general decode when a sampled texel is subnormal, infinity, or NaN.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_plain_general_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let last = pixels.len() - 1;
    let wv = i32x4_splat(w as i32);
    let offsets = |xs: Tap4, ys: Tap4| i32x4_add(i32x4_mul(ys, wv), xs);
    let mut acc = i32x4_splat(-1);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) =
            fast_taps_plain_pair(x_bound, y_bound, x_repeat, y_repeat, u.0[q], v.0[q])
        else {
            return false;
        };
        let (p00, p10) = (offsets(x.0, y.0), offsets(x.1, y.0));
        let (p01, p11) = (offsets(x.0, y.1), offsets(x.1, y.1));
        acc = sample_f16_linear_plain_quad_acc(
            pixels, p00, p10, p01, p11, x.2, y.2, last, acc, out, q,
        );
    }
    i8x16_bitmask(acc) == 0xffff
}

/// Runtime-indexed table so `wasm-opt -O3` keeps the row-hoisted kernels out of the plain
/// batch frame instead of folding the single caller into a spill-heavy function.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
type F16LinearPlainFn =
    fn(&[[u16; 4]], usize, i32, i32, bool, bool, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const F16_LINEAR_PLAIN: [F16LinearPlainFn; 3] = [
    sample_f16_linear_plain_rows_4quads,
    sample_f16_linear_plain_vrs_row_4quads,
    sample_f16_linear_plain_general_4quads,
];

/// Linear Rgba16F batch for plain POT repeat or clamp wraps, with the wrap kinds passed at
/// runtime; false lets the caller retry with the general decode when a sampled texel is
/// subnormal, infinity, or NaN.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_linear_plain_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    h: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let count = w.saturating_mul(h);
    if count == 0 || pixels.len() != count {
        return false;
    }
    let mut idx = 2usize;
    if qm == 0xF {
        if v_all_equal(v) {
            idx = 1;
        } else if v_rows_uniform(v) && u_pairs_uniform_q0(u) {
            idx = 0;
        }
    }
    if F16_LINEAR_PLAIN[idx](
        pixels, w, x_bound, y_bound, x_repeat, y_repeat, u, v, qm, out,
    ) {
        return true;
    }
    if idx != 2 {
        return F16_LINEAR_PLAIN[2](
            pixels, w, x_bound, y_bound, x_repeat, y_repeat, u, v, qm, out,
        );
    }
    false
}

/// Samples one Rgba16F level for every active quad with `filter`; false when the level is not
/// Rgba16F storage or an axis needs the exact scalar wrap. Same taps and bilerp as the F32
/// kernel, with 4-wide half decode and one transpose per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(level) = f16_level(level, state) else {
        return false;
    };
    let (pixels, w, pot) = (level.pixels, level.w as usize, level.pot);
    let count = w.saturating_mul(level.h as usize);
    if count == 0 || pixels.len() != count {
        return false;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if filter == FilterMode::Linear {
        if let (Some((xr, xb)), Some((yr, yb))) =
            (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
        {
            let h = level.h as usize;
            if sample_f16_linear_plain_4quads(pixels, w, h, xb, yb, xr, yr, u, v, qm, out) {
                return true;
            }
        }
    }
    let shift = level.w.trailing_zeros();
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        if !sample_f16_level_quad_into(
            pixels, count, w, pot, shift, rs, rt, filter, u.0[q], v.0[q], out, q,
        ) {
            return false;
        }
    }
    true
}

/// One quad of [`sample_f16_level_4quads`], with taps gathered once and bilerp in `Lane4`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f16_level_quad_into(
    pixels: &[[u16; 4]],
    count: usize,
    w: usize,
    pot: bool,
    shift: u32,
    rs: TapRule,
    rt: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let last = count.wrapping_sub(1);
    match filter {
        FilterMode::Nearest => {
            let (Some(xs), Some(ys)) = (nearest_rule_4(rs, u), nearest_rule_4(rt, v)) else {
                return false;
            };
            let idx = f16_offsets(pot, xs, ys, shift, w, last);
            // The guard proves `last < pixels.len()`, so the tap gathers need no checks.
            if last >= pixels.len() {
                return false;
            }
            sample_f16_nearest_quad_into(pixels, idx, last, out, q);
        }
        FilterMode::Linear => {
            let (Some(x), Some(y)) = (fast_taps_rule(rs, u), fast_taps_rule(rt, v)) else {
                return false;
            };
            let p00 = f16_offsets(pot, x.0, y.0, shift, w, last);
            let p10 = f16_offsets(pot, x.1, y.0, shift, w, last);
            let p01 = f16_offsets(pot, x.0, y.1, shift, w, last);
            let p11 = f16_offsets(pot, x.1, y.1, shift, w, last);
            // The guard proves `last < pixels.len()`, so the tap gathers need no checks.
            if last >= pixels.len() {
                return false;
            }
            sample_f16_linear_quad_into(pixels, p00, p10, p01, p11, x.2, y.2, last, out, q);
        }
    }
    true
}

/// Hot linear U8 path for `Clamp`/`PotRepeat` axes: integer taps, no modulo, no traps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_pot_quad(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    let taps = match (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    let pix = pixels.get(..count).filter(|_| count != 0);
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let (Some((x, y)), Some(pix)) = (taps, pix) else {
        return sample_u8_general(
            pixels,
            w,
            ws.axis(),
            wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            ws.size(),
            wt.size(),
        );
    };
    blend_quad_masked(pix, w.trailing_zeros(), x, y)
}

/// `sample_u8_linear_pot_quad` writing quad `q` straight into `out`, with no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_pot_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let count = w.saturating_mul(height as usize);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some((xr, xb)), Some((yr, yb))) = (plain_pot_rule(ws), plain_pot_rule(wt)) {
        let x_size = Lane4::splat_f32((xb + 1) as f32);
        let y_size = Lane4::splat_f32((yb + 1) as f32);
        let taps = match (xr, yr) {
            (true, true) => fast_taps_pot_pair::<true, true>(xb, yb, x_size, y_size, u, v),
            (true, false) => fast_taps_pot_pair::<true, false>(xb, yb, x_size, y_size, u, v),
            (false, true) => fast_taps_pot_pair::<false, true>(xb, yb, x_size, y_size, u, v),
            (false, false) => fast_taps_pot_pair::<false, false>(xb, yb, x_size, y_size, u, v),
        };
        let Some((x, y)) = taps else {
            sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
            return;
        };
        let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
            sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
            return;
        };
        blend_quad_masked_into(out, q, pix, w.trailing_zeros(), x, y);
        return;
    }
    let taps = match (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    let Some((x, y)) = taps else {
        sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
        return;
    };
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
        sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
        return;
    };
    blend_quad_masked_into(out, q, pix, w.trailing_zeros(), x, y);
}

/// Integer taps for one axis of a plain POT rule, with `REPEAT` chosen at runtime.
#[inline(always)]
fn pot_axis_plain_bound(fl: Lane4, bound: i32, repeat: bool) -> (Tap4, Tap4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
        let i1 = i32x4_add(i0, i32x4_splat(1));
        let hi = i32x4_splat(bound);
        if repeat {
            (v128_and(i0, hi), v128_and(i1, hi))
        } else {
            let lo = i32x4_splat(0);
            (
                i32x4_min(i32x4_max(i0, lo), hi),
                i32x4_min(i32x4_max(i1, lo), hi),
            )
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fls = fl.to_f32s();
        let mut lo = [0usize; 4];
        let mut hi = [0usize; 4];
        for l in 0..4 {
            let i0 = fls[l] as i32;
            let i1 = i0.wrapping_add(1);
            if repeat {
                lo[l] = (i0 & bound) as usize;
                hi[l] = (i1 & bound) as usize;
            } else {
                lo[l] = i0.clamp(0, bound) as usize;
                hi[l] = i1.clamp(0, bound) as usize;
            }
        }
        (tap4_from_array(lo), tap4_from_array(hi))
    }
}

/// Non-mirror POT axis rule: `(is_repeat, size - 1)`; `None` for mirrored repeat.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn plain_pot_rule(wrap: FastWrap) -> Option<(bool, i32)> {
    match wrap {
        FastWrap::PotRepeat(mask) => Some((true, mask)),
        FastWrap::Clamp(max) => Some((false, max)),
        FastWrap::PotMirroredRepeat(_) => None,
    }
}

/// Plain POT repeat or clamp rule of a resolved `AxisWrap`.
#[inline(always)]
fn plain_axis_wrap(wrap: AxisWrap) -> Option<(bool, i32)> {
    match wrap {
        AxisWrap::PotRepeat(mask) => Some((true, mask)),
        AxisWrap::Clamp(max) => Some((false, max)),
        AxisWrap::NpotRepeat(_) | AxisWrap::Mirror(_) => None,
    }
}

/// Four-quad sRGB POT batch with one shared V row pair, caching decoded columns across quads.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_srgb_linear_pot_rows_4quads(
    level: &SrgbLevel<'_>,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) -> bool {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return false;
    }
    let half = Lane4::splat_f32(0.5);
    let y = v.0[0].mul_sub(y_size, half);
    let fly = y.floor();
    if !fly.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return false;
    }
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    let shift = level.w.trailing_zeros();
    let row0 = i32x4_shl(y0, shift);
    let row1 = i32x4_shl(y1, shift);
    if !rows_uniform(row0, row1) {
        return false;
    }
    let fy = y.sub(fly);
    let (r0, r1) = (tap_lane::<0>(row0), tap_lane::<0>(row1));
    let mask = pixels.len() - 1;
    let limit = Lane4::splat_f32(1e9);
    let mut cached_xa = usize::MAX;
    let mut cached_xb = usize::MAX;
    let mut top_xa = Lane4::zero();
    let mut top_xb = Lane4::zero();
    let mut bot_xa = Lane4::zero();
    let mut bot_xb = Lane4::zero();
    let mut fallback = 0u8;
    for q in 0..4 {
        let x = u.0[q].mul_sub(x_size, half);
        let flx = x.floor();
        if !flx.abs().lt(limit).mask_all() {
            fallback |= 1 << q;
            continue;
        }
        let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
        if !x_taps_uniform(x0, x1) {
            fallback |= 1 << q;
            continue;
        }
        let fx = x.sub(flx);
        let (xa, xb) = (tap_lane::<0>(x0), tap_lane::<0>(x1));
        if xa != cached_xa || xb != cached_xb {
            if xa == cached_xb {
                top_xa = top_xb;
                bot_xa = bot_xb;
            } else {
                top_xa = srgb_u8_to_lane4(pixels[(r0 | xa) & mask]);
                bot_xa = srgb_u8_to_lane4(pixels[(r1 | xa) & mask]);
            }
            top_xb = srgb_u8_to_lane4(pixels[(r0 | xb) & mask]);
            bot_xb = srgb_u8_to_lane4(pixels[(r1 | xb) & mask]);
            cached_xa = xa;
            cached_xb = xb;
        }
        let quad = srgb_blend_uniform_corners(top_xa, top_xb, bot_xa, bot_xb, fx, fy);
        write_quad_into(out, q, quad);
    }
    if fallback != 0 {
        for q in 0..4 {
            if fallback & (1 << q) == 0 {
                continue;
            }
            let Some((x, y)) =
                fast_taps_pot_pair_dyn(x_bound, y_bound, x_repeat, y_repeat, u.0[q], v.0[q])
            else {
                srgb_linear_quad_exact_into(level, u.0[q], v.0[q], out, q);
                continue;
            };
            srgb_linear_pot_color_into(level, x, y, out, q);
        }
    }
    true
}

/// sRGB linear batch for plain POT wraps, with both axis rules fixed at compile time.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_srgb_linear_pot_4quads_plain<const XR: bool, const YR: bool>(
    level: &SrgbLevel<'_>,
    x_bound: i32,
    y_bound: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (x_size, y_size) = (
        Lane4::splat_f32((x_bound + 1) as f32),
        Lane4::splat_f32((y_bound + 1) as f32),
    );
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if qm == 0xF
        && v_rows_uniform(v)
        && sample_srgb_linear_pot_rows_4quads(
            level, x_bound, y_bound, XR, YR, x_size, y_size, u, v, out,
        )
    {
        return;
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let taps = fast_taps_pot_pair::<XR, YR>(x_bound, y_bound, x_size, y_size, u.0[q], v.0[q]);
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        let taps = fast_taps_pot_pair_dyn(x_bound, y_bound, XR, YR, u.0[q], v.0[q]);
        let Some((x, y)) = taps else {
            srgb_linear_quad_exact_into(level, u.0[q], v.0[q], out, q);
            continue;
        };
        srgb_linear_pot_color_into(level, x, y, out, q);
    }
}

/// Integer taps for one axis of a plain POT rule, with `REPEAT` fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_axis_plain<const REPEAT: bool>(fl: Lane4, hi: v128) -> (Tap4, Tap4) {
    let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
    let i1 = i32x4_add(i0, i32x4_splat(1));
    if REPEAT {
        (v128_and(i0, hi), v128_and(i1, hi))
    } else {
        let lo = i32x4_splat(0);
        (
            i32x4_min(i32x4_max(i0, lo), hi),
            i32x4_min(i32x4_max(i1, lo), hi),
        )
    }
}

/// Both axes' bilinear taps for one quad, with the wrap kinds fixed at compile time so the
/// quad loop has no per-quad rule dispatch and only one range guard for both axes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fast_taps_pot_pair<const XR: bool, const YR: bool>(
    x_bound: i32,
    y_bound: i32,
    x_size: Lane4,
    y_size: Lane4,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let x = u.mul_sub(x_size, half);
    let y = v.mul_sub(y_size, half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = pot_axis_plain::<XR>(flx, i32x4_splat(x_bound));
    let (y0, y1) = pot_axis_plain::<YR>(fly, i32x4_splat(y_bound));
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// True when every quad shares one V vector with equal top-row and bottom-row lane pairs.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn v_rows_uniform(v: &Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let v0 = v.0[0].0;
        let swapped = i32x4_shuffle::<1, 0, 3, 2>(v0, v0);
        if !Lane4(i32x4_eq(v128_xor(v0, swapped), i32x4_splat(0))).mask_all() {
            return false;
        }
        let diff = v128_or(
            v128_or(v128_xor(v.0[1].0, v0), v128_xor(v.0[2].0, v0)),
            v128_xor(v.0[3].0, v0),
        );
        Lane4(i32x4_eq(diff, i32x4_splat(0))).mask_all()
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v0 = v.0[0].0;
        if v0[0] != v0[1] || v0[2] != v0[3] {
            return false;
        }
        v.0[1].0 == v0 && v.0[2].0 == v0 && v.0[3].0 == v0
    }
}

/// True when all 16 lanes of `v` are bit-identical, the VRS scanline strip layout.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn v_all_equal(v: &Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let v0 = v.0[0].0;
        let splat = i32x4_shuffle::<0, 0, 0, 0>(v0, v0);
        let diff = v128_or(
            v128_or(v128_xor(v0, splat), v128_xor(v.0[1].0, v0)),
            v128_or(v128_xor(v.0[2].0, v0), v128_xor(v.0[3].0, v0)),
        );
        Lane4(i32x4_eq(diff, i32x4_splat(0))).mask_all()
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v0 = v.0[0].0;
        if v0[0] != v0[1] || v0[0] != v0[2] || v0[0] != v0[3] {
            return false;
        }
        v.0[1].0 == v0 && v.0[2].0 == v0 && v.0[3].0 == v0
    }
}

/// True when quad 0's U lanes share vertical pairs, the layout the row-hoisted path needs.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn u_pairs_uniform_q0(u: &Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let u0 = u.0[0].0;
        let swapped = i32x4_shuffle::<2, 3, 0, 1>(u0, u0);
        Lane4(i32x4_eq(v128_xor(u0, swapped), i32x4_splat(0))).mask_all()
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let u0 = u.0[0].0;
        u0[0] == u0[2] && u0[1] == u0[3]
    }
}

/// True when both pre-shifted row vectors have one value for all four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn rows_uniform(row0: v128, row1: v128) -> bool {
    let s0 = i32x4_shuffle::<0, 0, 0, 0>(row0, row0);
    let s1 = i32x4_shuffle::<0, 0, 0, 0>(row1, row1);
    Lane4(v128_and(i32x4_eq(row0, s0), i32x4_eq(row1, s1))).mask_all()
}

/// True when both pre-shifted row vectors have equal top-row and bottom-row pairs.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn rows_paired(row0: v128, row1: v128) -> bool {
    let s0 = i32x4_shuffle::<1, 0, 3, 2>(row0, row0);
    let s1 = i32x4_shuffle::<1, 0, 3, 2>(row1, row1);
    Lane4(v128_and(i32x4_eq(row0, s0), i32x4_eq(row1, s1))).mask_all()
}

/// True when both tap vectors have one value for all four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn x_taps_uniform(x0: v128, x1: v128) -> bool {
    let s0 = i32x4_shuffle::<0, 0, 0, 0>(x0, x0);
    let s1 = i32x4_shuffle::<0, 0, 0, 0>(x1, x1);
    Lane4(v128_and(i32x4_eq(x0, s0), i32x4_eq(x1, s1))).mask_all()
}

/// True when the top and bottom lanes of both X tap vectors match.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn x_pairs_uniform(x0: v128, x1: v128) -> bool {
    let s0 = i32x4_shuffle::<2, 3, 0, 1>(x0, x0);
    let s1 = i32x4_shuffle::<2, 3, 0, 1>(x1, x1);
    Lane4(v128_and(i32x4_eq(x0, s0), i32x4_eq(x1, s1))).mask_all()
}

/// Gathers the four corner words of one quad from pre-shifted row bases and X taps.
/// Uniform X taps share each corner across lanes, so magnified strips gather 4 or 8
/// texels instead of 16.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn masked_taps_rows<const ROWS_SAME: bool>(
    pixels: &[[u8; 4]],
    mask: usize,
    row0: v128,
    row1: v128,
    x0: v128,
    x1: v128,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
    if x_taps_uniform(x0, x1) {
        let xa = tap_lane::<0>(x0);
        let xb = tap_lane::<0>(x1);
        if ROWS_SAME {
            let r0 = tap_lane::<0>(row0);
            let r1 = tap_lane::<0>(row1);
            let t00 = texel(r0 | xa);
            let t10 = texel(r0 | xb);
            let t01 = texel(r1 | xa);
            let t11 = texel(r1 | xb);
            return ([t00; 4], [t10; 4], [t01; 4], [t11; 4]);
        }
        let (r0t, r0b) = (tap_lane::<0>(row0), tap_lane::<2>(row0));
        let (r1t, r1b) = (tap_lane::<0>(row1), tap_lane::<2>(row1));
        let (t00t, t00b) = (texel(r0t | xa), texel(r0b | xa));
        let (t10t, t10b) = (texel(r0t | xb), texel(r0b | xb));
        let (t01t, t01b) = (texel(r1t | xa), texel(r1b | xa));
        let (t11t, t11b) = (texel(r1t | xb), texel(r1b | xb));
        return (
            [t00t, t00t, t00b, t00b],
            [t10t, t10t, t10b, t10b],
            [t01t, t01t, t01b, t01b],
            [t11t, t11t, t11b, t11b],
        );
    }
    let idx00 = tap_array(v128_or(row0, x0));
    let idx10 = tap_array(v128_or(row0, x1));
    let idx01 = tap_array(v128_or(row1, x0));
    let idx11 = tap_array(v128_or(row1, x1));
    let mut p00 = [0u32; 4];
    let mut p10 = [0u32; 4];
    let mut p01 = [0u32; 4];
    let mut p11 = [0u32; 4];
    for l in 0..4 {
        p00[l] = texel(idx00[l]);
        p10[l] = texel(idx10[l]);
        p01[l] = texel(idx01[l]);
        p11[l] = texel(idx11[l]);
    }
    (p00, p10, p01, p11)
}

/// Resolves the shared V taps, row bases and vertical weight of a constant-V POT strip.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_v_rows<const YR: bool>(
    v: &Lane16,
    y_bound: i32,
    w_shift: u32,
    y_size: Lane4,
) -> Option<(v128, v128, v128)> {
    let half = Lane4::splat_f32(0.5);
    let y = v.0[0].mul_sub(y_size, half);
    let fly = y.floor();
    if !fly.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let (y0, y1) = pot_axis_plain::<YR>(fly, i32x4_splat(y_bound));
    Some((
        i32x4_shl(y0, w_shift),
        i32x4_shl(y1, w_shift),
        fixed_weights4(y.sub(fly)),
    ))
}

/// Four-quad POT linear batch for non-mirrored wraps; false when a quad leaves the fast range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_pot_4quads_plain<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    w_shift: u32,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    if pix.is_empty() {
        return false;
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) =
            fast_taps_pot_pair::<XR, YR>(x_bound, y_bound, x_size, y_size, u.0[q], v.0[q])
        else {
            return false;
        };
        blend_quad_masked_into(out, q, pix, w_shift, x, y);
    }
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_pot_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 {
        sample_u8_linear_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let Some(pix) = pixels.get(..count) else {
        sample_u8_linear_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some((xr, xb)), Some((yr, yb))) = (plain_pot_rule(ws), plain_pot_rule(wt)) {
        let x_size = Lane4::splat_f32((xb + 1) as f32);
        let y_size = Lane4::splat_f32((yb + 1) as f32);
        let w_shift = w.trailing_zeros();
        let ok = match (xr, yr) {
            (true, true) => sample_u8_linear_pot_4quads_plain::<true, true>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
            (true, false) => sample_u8_linear_pot_4quads_plain::<true, false>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
            (false, true) => sample_u8_linear_pot_4quads_plain::<false, true>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
            (false, false) => sample_u8_linear_pot_4quads_plain::<false, false>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
        };
        if ok {
            return;
        }
        sample_u8_linear_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    sample_u8_linear_pot_4quads_mirror(pix, w, h, ws, wt, u, v, qm, out);
}

/// Cold POT linear batch for mirrored wraps; mirrors and huge UVs keep the exact wrap.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_pot_4quads_mirror(
    pix: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    // Both wrap rules are classified once per batch, so the loop only computes taps.
    let (rs, rt) = (TapRule::new(ws), TapRule::new(wt));
    let w_shift = w.trailing_zeros();
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_pot(rs, u.0[q]), fast_taps_pot(rt, v.0[q])) else {
            sample_u8_linear_pot_4quads_short(pix, w, h, ws, wt, u, v, qm, out);
            return;
        };
        blend_quad_masked_into(out, q, pix, w_shift, x, y);
    }
}

/// Gathers the four corner words of one quad whose row bases are scalar, from the two row
/// slices. Uniform X taps share each corner across lanes, so magnified strips gather 4 or 8
/// texels instead of 16.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn masked_taps_rows_same_v(
    r0_row: &[[u8; 4]],
    r1_row: &[[u8; 4]],
    x0: v128,
    x1: v128,
) -> [v128; 4] {
    let m0 = r0_row.len() - 1;
    let m1 = r1_row.len() - 1;
    let texel0 = |index: usize| u32::from_le_bytes(r0_row[index & m0]);
    let texel1 = |index: usize| u32::from_le_bytes(r1_row[index & m1]);
    if x_taps_uniform(x0, x1) {
        let xa = tap_lane::<0>(x0);
        let xb = tap_lane::<0>(x1);
        let t00 = texel0(xa) as i32;
        let t10 = texel0(xb) as i32;
        let t01 = texel1(xa) as i32;
        let t11 = texel1(xb) as i32;
        return [
            i32x4_splat(t00),
            i32x4_splat(t10),
            i32x4_splat(t01),
            i32x4_splat(t11),
        ];
    }
    if x_pairs_uniform(x0, x1) {
        let (xa0, xa1) = (tap_lane::<0>(x0), tap_lane::<1>(x0));
        let (xb0, xb1) = (tap_lane::<0>(x1), tap_lane::<1>(x1));
        let (r0a, r0b) = (texel0(xa0), texel0(xa1));
        let (r0c, r0d) = (texel0(xb0), texel0(xb1));
        let (r1a, r1b) = (texel1(xa0), texel1(xa1));
        let (r1c, r1d) = (texel1(xb0), texel1(xb1));
        return [
            u32x4(r0a, r0b, r0a, r0b),
            u32x4(r0c, r0d, r0c, r0d),
            u32x4(r1a, r1b, r1a, r1b),
            u32x4(r1c, r1d, r1c, r1d),
        ];
    }
    let (a0, a1, a2, a3) = (
        tap_lane::<0>(x0),
        tap_lane::<1>(x0),
        tap_lane::<2>(x0),
        tap_lane::<3>(x0),
    );
    let (b0, b1, b2, b3) = (
        tap_lane::<0>(x1),
        tap_lane::<1>(x1),
        tap_lane::<2>(x1),
        tap_lane::<3>(x1),
    );
    [
        u32x4(texel0(a0), texel0(a1), texel0(a2), texel0(a3)),
        u32x4(texel0(b0), texel0(b1), texel0(b2), texel0(b3)),
        u32x4(texel1(a0), texel1(a1), texel1(a2), texel1(a3)),
        u32x4(texel1(b0), texel1(b1), texel1(b2), texel1(b3)),
    ]
}

/// Row-hoisted packed POT batch: constant V across the strip resolves the V taps, row
/// bases and vertical weights once, leaving each quad only its X taps and gathers.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_packed_pot_4quads_rows<const XR: bool, const YR: bool, const ROWS_SAME: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    x_size: Lane4,
    u: &Lane16,
    row0: v128,
    row1: v128,
    wy: v128,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    if pix.is_empty() {
        return false;
    }
    let half = Lane4::splat_f32(0.5);
    let limit = Lane4::splat_f32(1e9);
    if ROWS_SAME {
        let w = x_bound as usize + 1;
        if w == 0 {
            return false;
        }
        let r0 = tap_lane::<0>(row0);
        let r1 = tap_lane::<0>(row1);
        let Some(r0_row) = pix.get(r0..r0 + w) else {
            return false;
        };
        let Some(r1_row) = pix.get(r1..r1 + w) else {
            return false;
        };
        if r0_row.len() != w || r1_row.len() != w || r0_row.is_empty() || r1_row.is_empty() {
            return false;
        }
        for q in 0..4 {
            let x = u.0[q].mul_sub(x_size, half);
            let flx = x.floor();
            if !flx.abs().lt(limit).mask_all() {
                return false;
            }
            let (x0, x1) = pot_axis_plain::<XR>(flx, i32x4_splat(x_bound));
            let wx = fixed_weights4(x.sub(flx));
            let c = masked_taps_rows_same_v(r0_row, r1_row, x0, x1);
            let ch = bilerp_rgba8_quad_v(c[0], c[1], c[2], c[3], wx, wy);
            let px = pack_bilerp_quad_i32(ch, alpha_mask);
            let base = (q & 3) * 4;
            out[base] = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
            out[base + 1] = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
            out[base + 2] = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
            out[base + 3] = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
        }
        return true;
    }
    let mask = pix.len() - 1;
    for q in 0..4 {
        let x = u.0[q].mul_sub(x_size, half);
        let flx = x.floor();
        if !flx.abs().lt(limit).mask_all() {
            return false;
        }
        let (x0, x1) = pot_axis_plain::<XR>(flx, i32x4_splat(x_bound));
        let wx = fixed_weights4(x.sub(flx));
        let (p00, p10, p01, p11) = masked_taps_rows::<ROWS_SAME>(pix, mask, row0, row1, x0, x1);
        let ch = bilerp_rgba8_quad_i32(p00, p10, p01, p11, wx, wy);
        let px = pack_bilerp_quad_i32(ch, alpha_mask);
        let base = (q & 3) * 4;
        out[base] = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
        out[base + 1] = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
        out[base + 2] = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
        out[base + 3] = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
    }
    true
}

/// Packed RGBA8 POT linear batch for non-mirrored wraps; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_packed_pot_4quads_plain<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    w_shift: u32,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    if qm == 0xF && v_rows_uniform(v) {
        let Some((row0, row1, wy)) = pot_v_rows::<YR>(v, y_bound, w_shift, y_size) else {
            return false;
        };
        if rows_uniform(row0, row1) {
            return sample_u8_packed_pot_4quads_rows::<XR, YR, true>(
                pix, x_bound, x_size, u, row0, row1, wy, alpha_mask, out,
            );
        }
        return sample_u8_packed_pot_4quads_rows::<XR, YR, false>(
            pix, x_bound, x_size, u, row0, row1, wy, alpha_mask, out,
        );
    }
    sample_u8_packed_pot_4quads_generic::<XR, YR>(
        pix, x_bound, y_bound, w_shift, x_size, y_size, u, v, qm, alpha_mask, out,
    )
}

/// Generic POT packed batch, kept out of line so the constant-V dispatcher stays spill-free.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_packed_pot_4quads_generic<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    w_shift: u32,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    if pix.is_empty() {
        return false;
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) =
            fast_taps_pot_pair::<XR, YR>(x_bound, y_bound, x_size, y_size, u.0[q], v.0[q])
        else {
            return false;
        };
        let (p00, p10, p01, p11) = masked_taps(pix, w_shift, x, y);
        let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
        let ch = bilerp_rgba8_quad_i32(p00, p10, p01, p11, wx, wy);
        let px = pack_bilerp_quad_i32(ch, alpha_mask);
        let base = q * 4;
        out[base] = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
        out[base + 1] = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
        out[base + 2] = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
        out[base + 3] = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
    }
    true
}

/// One bound 2D sample unit resolved once for a run of taps that share a sampler, so a
/// multi-tap kernel skips the level, filter, wrap and buffer dispatch on every tap.
#[derive(Clone, Copy)]
pub struct Fast2DUnit<'a> {
    pixels: &'a [[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
}

/// Resolves a bound unit to the widest 4-quad linear POT kernel a tap run can reuse. The
/// conditions mirror [`sample_2d_16_bound`] exactly; anything else keeps the general path.
pub fn resolve_fast_2d<'a>(tex: &'a Texture, state: &SamplerState) -> Option<Fast2DUnit<'a>> {
    let (levels, dims) = tex.level_window(0, state)?;
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return None;
    }
    let level = levels.first()?;
    let single = state.mip_filter == MipFilterMode::None || levels.len() <= 1;
    if !single || state.min_filter != state.mag_filter || state.min_filter != FilterMode::Linear {
        return None;
    }
    if level.is_srgb() {
        return None;
    }
    let pot = pot_u8_linear(level, state)?;
    let count = (pot.w as usize).saturating_mul(pot.h as usize);
    let pixels = pot.pixels.get(..count)?;
    Some(Fast2DUnit {
        pixels,
        w: pot.w,
        h: pot.h,
        ws: pot.ws,
        wt: pot.wt,
    })
}

impl Fast2DUnit<'_> {
    /// Samples each live quad of a 16-lane batch, on the kernel
    /// [`sample_2d_16_bound`] would have reached after its own dispatch.
    pub fn sample_into(&self, u: &Lane16, v: &Lane16, active: &Lane16, out: &mut [Lane16; 4]) {
        // The same quad-mask contract `sample_2d_16_bound` uses, so a dead batch leaves `out`
        // untouched exactly as it does there.
        let qm = if active.mask_all() {
            0xF
        } else {
            let qm = active_mask(active);
            if qm == 0 {
                return;
            }
            clear_inactive_mask(qm, out);
            qm
        };
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if let (Some((xr, xb)), Some((yr, yb))) = (plain_pot_rule(self.ws), plain_pot_rule(self.wt))
        {
            let x_size = Lane4::splat_f32((xb + 1) as f32);
            let y_size = Lane4::splat_f32((yb + 1) as f32);
            let w_shift = self.w.trailing_zeros();
            let done = match (xr, yr) {
                (true, true) => sample_u8_linear_pot_4quads_plain::<true, true>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
                (true, false) => sample_u8_linear_pot_4quads_plain::<true, false>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
                (false, true) => sample_u8_linear_pot_4quads_plain::<false, true>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
                (false, false) => sample_u8_linear_pot_4quads_plain::<false, false>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
            };
            if done {
                return;
            }
        }
        sample_u8_linear_pot_4quads_mirror(
            self.pixels,
            self.w,
            self.h,
            self.ws,
            self.wt,
            u,
            v,
            qm,
            out,
        );
    }

    /// Samples each live quad straight into packed RGBA8 pixels `out[q * 4..q * 4 + 4]`,
    /// matching `sample_into` plus `pack_rgba8_quad` with `alpha_byte` ORed into alpha.
    /// Returns false for mirrored wraps or UVs past the fast tap range; `out` is then
    /// unspecified and the caller falls back to `sample_into`.
    pub fn sample_u8_packed_4quads(
        &self,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        alpha_byte: u8,
        out: &mut [[u8; 4]; 16],
    ) -> bool {
        if qm == 0 {
            return true;
        }
        if matches!(self.ws, FastWrap::PotMirroredRepeat(_))
            || matches!(self.wt, FastWrap::PotMirroredRepeat(_))
        {
            return false;
        }
        let zero_px = [0, 0, 0, alpha_byte];
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                let base = q * 4;
                out[base] = zero_px;
                out[base + 1] = zero_px;
                out[base + 2] = zero_px;
                out[base + 3] = zero_px;
            }
        }
        let w_shift = self.w.trailing_zeros();
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let (Some((xr, xb)), Some((yr, yb))) =
                (plain_pot_rule(self.ws), plain_pot_rule(self.wt))
            else {
                return false;
            };
            let alpha_mask = i32x4_shl(i32x4_splat(alpha_byte as i32), 24);
            let x_size = Lane4::splat_f32((xb + 1) as f32);
            let y_size = Lane4::splat_f32((yb + 1) as f32);
            match (xr, yr) {
                (true, true) => sample_u8_packed_pot_4quads_plain::<true, true>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    alpha_mask,
                    out,
                ),
                (true, false) => sample_u8_packed_pot_4quads_plain::<true, false>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    alpha_mask,
                    out,
                ),
                (false, true) => sample_u8_packed_pot_4quads_plain::<false, true>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    alpha_mask,
                    out,
                ),
                (false, false) => sample_u8_packed_pot_4quads_plain::<false, false>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    alpha_mask,
                    out,
                ),
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let (rs, rt) = (TapRule::new(self.ws), TapRule::new(self.wt));
            for q in 0..4 {
                if qm & (1 << q) == 0 {
                    continue;
                }
                let (Some(x), Some(y)) = (fast_taps_pot(rs, u.0[q]), fast_taps_pot(rt, v.0[q]))
                else {
                    return false;
                };
                let (p00, p10, p01, p11) = masked_taps(self.pixels, w_shift, x, y);
                let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
                let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
                let ch: [[i32; 4]; 4] = core::array::from_fn(|c| px[c].to_f32s().map(|f| f as i32));
                let base = q * 4;
                for l in 0..4 {
                    out[base + l] = [
                        round_bilerp_channel_i32(ch[0][l]),
                        round_bilerp_channel_i32(ch[1][l]),
                        round_bilerp_channel_i32(ch[2][l]),
                        round_bilerp_channel_i32(ch[3][l]) | alpha_byte,
                    ];
                }
            }
            true
        }
    }
}

/// Hot linear U8 path for any axis size: row-major taps, no modulo, no traps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_npot_quad(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    let taps = match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let (Some((x, y)), Some(pix)) = (taps, pixels.get(..count).filter(|_| count != 0)) else {
        return sample_u8_general(
            pixels,
            w,
            ws,
            wt,
            u.to_f32s(),
            v.to_f32s(),
            w as u32,
            height,
        );
    };
    blend_quad_npot(pix, w, x, y)
}

/// `sample_u8_linear_npot_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_npot_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let count = w.saturating_mul(height as usize);
    let taps = match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let (Some((x, y)), Some(pix)) = (taps, pixels.get(..count).filter(|_| count != 0)) else {
        let color = sample_u8_linear_npot_quad(pixels, w, height, u, v, ws, wt);
        out[0].0[q] = color[0];
        out[1].0[q] = color[1];
        out[2].0[q] = color[2];
        out[3].0[q] = color[3];
        return;
    };
    blend_quad_npot_into(out, q, pix, w, x, y);
}

/// Non-mirror axis kinds for the const-specialized NPOT linear batch.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const NPOT_KIND_POT_REPEAT: u8 = 0;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const NPOT_KIND_CLAMP: u8 = 1;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const NPOT_KIND_REPEAT: u8 = 2;

/// Axis kind and bound of a non-mirror NPOT wrap; `None` for mirrored repeat.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn plain_npot_rule(wrap: AxisWrap) -> Option<(u8, i32)> {
    match wrap {
        AxisWrap::PotRepeat(mask) => Some((NPOT_KIND_POT_REPEAT, mask)),
        AxisWrap::Clamp(max) => Some((NPOT_KIND_CLAMP, max)),
        AxisWrap::NpotRepeat(size) => Some((NPOT_KIND_REPEAT, size)),
        AxisWrap::Mirror(_) => None,
    }
}

/// Axis size in texels for a plain NPOT rule kind and bound.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_axis_size(kind: u8, bound: i32) -> u32 {
    if kind == NPOT_KIND_REPEAT {
        bound as u32
    } else {
        (bound + 1) as u32
    }
}

/// Integer taps for one axis of a plain NPOT rule, with the kind fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_axis_plain<const KIND: u8>(fl: Lane4, bound: i32) -> Option<(Tap4, Tap4)> {
    if KIND == NPOT_KIND_REPEAT {
        // `|fl| < 4n` keeps the wrap to two additions and three subtractions: no divide.
        if !fl.abs().lt(Lane4::splat_f32((4 * bound) as f32)).mask_all() {
            return None;
        }
        let zero = i32x4_splat(0);
        let n4 = i32x4_splat(bound);
        let two_n = i32x4_splat(2 * bound);
        let mut i = crate::math::trunc_i32_bounded_v128(fl.0);
        i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
        i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
        for _ in 0..3 {
            i = lane_select_i32(i, i32x4_sub(i, n4), i32x4_lt(i, n4));
        }
        let next = i32x4_add(i, i32x4_splat(1));
        Some((i, lane_select_i32(next, zero, i32x4_lt(next, n4))))
    } else if KIND == NPOT_KIND_POT_REPEAT {
        Some(pot_axis_plain::<true>(fl, i32x4_splat(bound)))
    } else {
        Some(pot_axis_plain::<false>(fl, i32x4_splat(bound)))
    }
}

/// Both axes' bilinear taps for one NPOT quad, with both wrap kinds fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fast_taps_npot_pair<const XK: u8, const YK: u8>(
    x_bound: i32,
    y_bound: i32,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    if XK == NPOT_KIND_CLAMP && YK == NPOT_KIND_CLAMP {
        return Some((clamp_linear_taps(u, x_bound), clamp_linear_taps(v, y_bound)));
    }
    let half = Lane4::splat_f32(0.5);
    let x = u
        .mul(Lane4::splat_f32(npot_axis_size(XK, x_bound) as f32))
        .sub(half);
    let y = v
        .mul(Lane4::splat_f32(npot_axis_size(YK, y_bound) as f32))
        .sub(half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = npot_axis_plain::<XK>(flx, x_bound)?;
    let (y0, y1) = npot_axis_plain::<YK>(fly, y_bound)?;
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Bilinear taps for one mirrored axis, with the power-of-two rule fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn mirror_axis_taps<const POT: bool>(size: i32, c: Lane4) -> Option<QuadAxis> {
    let half = Lane4::splat_f32(0.5);
    let size_f = Lane4::splat_f32(size as f32);
    if POT {
        if !c.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
            return None;
        }
        let p = c.floor();
        let f = c.sub(p);
        let bit = v128_and(crate::math::trunc_i32_bounded_v128(p.0), i32x4_splat(1));
        let odd = Lane4(i32x4_ne(bit, i32x4_splat(0)));
        let one = Lane4::splat_f32(1.0);
        let mirrored = Lane4::select(odd, one.sub(f), f);
        let x = mirrored.mul(size_f).sub(half);
        let fl = x.floor();
        if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
            return None;
        }
        let bound = size - 1;
        let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
        let i1 = i32x4_add(i0, i32x4_splat(1));
        Some((mirror_taps(i0, bound), mirror_taps(i1, bound), x.sub(fl)))
    } else {
        let x = c.mul(size_f).sub(half);
        TapRule {
            kind: TapKind::NpotMirror,
            bound: size,
        }
        .npot_mirror_taps(x)
    }
}

/// Four-quad NPOT linear batch for two mirrored axes; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_npot_4quads_mirror2<const XPOT: bool, const YPOT: bool>(
    pix: &[[u8; 4]],
    x_size: i32,
    y_size: i32,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (
            mirror_axis_taps::<XPOT>(x_size, u.0[q]),
            mirror_axis_taps::<YPOT>(y_size, v.0[q]),
        ) else {
            return false;
        };
        blend_quad_npot_into(out, q, pix, row, x, y);
    }
    true
}

/// Four-quad NPOT linear batch for non-mirrored wraps; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_npot_4quads_plain<const XK: u8, const YK: u8>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) = fast_taps_npot_pair::<XK, YK>(x_bound, y_bound, u.0[q], v.0[q]) else {
            return false;
        };
        blend_quad_npot_into(out, q, pix, row, x, y);
    }
    true
}

/// Runtime-indexed table of the const-specialized NPOT linear arms; keeps `wasm-opt -O3`
/// from inlining all nine quad loops into the batch entry.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
type NpotLinearPlainFn =
    fn(&[[u8; 4]], i32, i32, usize, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const NPOT_LINEAR_PLAIN: [NpotLinearPlainFn; 9] = [
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_POT_REPEAT, NPOT_KIND_POT_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_POT_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_POT_REPEAT, NPOT_KIND_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_CLAMP, NPOT_KIND_POT_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_CLAMP, NPOT_KIND_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_REPEAT, NPOT_KIND_POT_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_REPEAT, NPOT_KIND_REPEAT>,
];

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const NPOT_LINEAR_MIRROR: [NpotLinearPlainFn; 4] = [
    sample_u8_linear_npot_4quads_mirror2::<true, true>,
    sample_u8_linear_npot_4quads_mirror2::<true, false>,
    sample_u8_linear_npot_4quads_mirror2::<false, true>,
    sample_u8_linear_npot_4quads_mirror2::<false, false>,
];

/// Runtime-indexed cold fallback table for the NPOT linear batch.
type NpotLinearFallbackFn =
    fn(&[[u8; 4]], u32, u32, AxisWrap, AxisWrap, &Lane16, &Lane16, u8, &mut [Lane16; 4]);

const NPOT_LINEAR_FALLBACK: [NpotLinearFallbackFn; 2] = [
    sample_u8_linear_npot_4quads_short,
    sample_u8_linear_npot_4quads_mirror,
];

/// 16-wide linear U8 path for any axis size, on the same TMU kernel as the POT batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_npot_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
        let fb = usize::from(qm & 1 != 0);
        NPOT_LINEAR_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (AxisWrap::Mirror(xn), AxisWrap::Mirror(yn)) = (ws, wt) {
        let row = w as usize;
        let xp = (xn as u32).is_power_of_two();
        let yp = (yn as u32).is_power_of_two();
        let idx = usize::from(!xp) * 2 + usize::from(!yp);
        if NPOT_LINEAR_MIRROR[idx](pix, xn, yn, row, u, v, qm, out) {
            return;
        }
        let fb = usize::from(qm & 1 != 0);
        NPOT_LINEAR_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some((xk, xb)), Some((yk, yb))) = (plain_npot_rule(ws), plain_npot_rule(wt)) {
        let row = w as usize;
        let ok = if xk == NPOT_KIND_CLAMP && yk == NPOT_KIND_CLAMP {
            sample_u8_linear_npot_4quads_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>(
                pix, xb, yb, row, u, v, qm, out,
            )
        } else {
            let idx = (xk as usize) * 3 + (yk as usize);
            NPOT_LINEAR_PLAIN[idx](pix, xb, yb, row, u, v, qm, out)
        };
        if ok {
            return;
        }
        let fb = usize::from(qm & 1 != 0);
        NPOT_LINEAR_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    sample_u8_linear_npot_4quads_mirror(pix, w, h, ws, wt, u, v, qm, out);
}

/// Cold NPOT linear batch for mirrored wraps; mirrors and huge UVs keep the exact wrap.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_npot_4quads_mirror(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || pixels.len() < count {
        sample_u8_linear_npot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let pix = &pixels[..count];
    let (rs, rt) = (TapRule::from_axis(ws), TapRule::from_axis(wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_rule(rs, u.0[q]), fast_taps_rule(rt, v.0[q])) else {
            sample_u8_linear_npot_4quads_short(pix, w, h, ws, wt, u, v, qm, out);
            return;
        };
        blend_quad_npot_into(out, q, pix, w as usize, x, y);
    }
}

/// Cold per-quad fallback for the NPOT linear batch: short buffers and huge coordinates.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_npot_4quads_short(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        sample_u8_linear_npot_quad_into(pixels, w as usize, h, u.0[q], v.0[q], ws, wt, out, q);
    }
}

/// Reads one RGBA8 texel at an index clamped to the non-empty slice.
#[inline(always)]
fn u8_lane_at(pixels: &[[u8; 4]], index: usize, last: usize) -> Lane4 {
    Lane4::from_u8x4(pixels[index.min(last)])
}

/// Runtime-indexed cold fallback table for the NPOT nearest batch.
type NpotNearestFallbackFn =
    fn(&[[u8; 4]], u32, u32, AxisWrap, AxisWrap, &Lane16, &Lane16, u8, &mut [Lane16; 4]);

#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_npot_fallback_wrap(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    sample_u8_nearest_npot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
}

const NPOT_NEAREST_FALLBACK: [NpotNearestFallbackFn; 2] = [
    sample_u8_nearest_npot_4quads_short,
    sample_u8_nearest_npot_fallback_wrap,
];

/// 16-wide nearest U8 path for any axis size: one row-major gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_npot_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
        let fb = usize::from(qm & 1 != 0);
        NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    let last = pix.len() - 1;
    let row = w as usize;
    let scale = Lane4::splat_f32(INV_255);
    // Both wrap rules are classified once per batch, so the loop only computes taps.
    let (rs, rt) = (TapRule::from_axis(ws), TapRule::from_axis(wt));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        let fb = usize::from(qm & 1 != 0);
        NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (
            plain_nearest_taps(rs, u.0[q]),
            plain_nearest_taps(rt, v.0[q]),
        ) else {
            let fb = usize::from(qm & 1 != 0);
            NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
            return;
        };
        let px = [
            u8_lane_at(pix, tap_lane::<0>(ys) * row + tap_lane::<0>(xs), last),
            u8_lane_at(pix, tap_lane::<1>(ys) * row + tap_lane::<1>(xs), last),
            u8_lane_at(pix, tap_lane::<2>(ys) * row + tap_lane::<2>(xs), last),
            u8_lane_at(pix, tap_lane::<3>(ys) * row + tap_lane::<3>(xs), last),
        ];
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
}

/// Cold per-quad fallback for the NPOT nearest batch, writing each active quad whole.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_npot_4quads_short(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    // The general nearest kernel keeps the exact scalar wrap for non-finite or huge UVs.
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let color = sample_u8_nearest_quad(
            pixels,
            w as usize,
            ws,
            wt,
            u.0[q].to_f32s(),
            v.0[q].to_f32s(),
            w,
            h,
        );
        write_quad_into(out, q, color);
    }
}

/// `(y << w_shift) | x` per lane, masked into the POT slice.
#[inline(always)]
fn nearest_offsets(xs: Tap4, ys: Tap4, w_shift: u32, mask: usize) -> [usize; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        tap_array(v128_or(i32x4_shl(ys, w_shift), xs)).map(|i| i & mask)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        core::array::from_fn(|l| ((ys[l] << w_shift) | xs[l]) & mask)
    }
}

/// Hot nearest U8 path for `Clamp`/`PotRepeat` axes: one masked gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_pot_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
        sample_u8_nearest_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    let shift = w.trailing_zeros();
    let mask = count - 1;
    let scale = Lane4::splat_f32(INV_255);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let x_size = Lane4::splat_f32(ws.size() as f32);
        let y_size = Lane4::splat_f32(wt.size() as f32);
        let limit = Lane4::splat_f32(1e9);
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let x = u.0[q].mul(x_size).floor();
            let y = v.0[q].mul(y_size).floor();
            if !x.abs().lt(limit).and(y.abs().lt(limit)).mask_all() {
                sample_u8_nearest_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
                return;
            }
            let xs = nearest_axis_fast(ws, x);
            let ys = nearest_axis_fast(wt, y);
            let offsets = nearest_offsets(xs, ys, shift, mask);
            let p0 = fetch_u8_lane(pix, offsets[0]);
            let p1 = fetch_u8_lane(pix, offsets[1]);
            let p2 = fetch_u8_lane(pix, offsets[2]);
            let p3 = fetch_u8_lane(pix, offsets[3]);
            let quad = Lane4::transpose4([p0, p1, p2, p3]);
            write_quad_into(
                out,
                q,
                [
                    quad[0].mul(scale),
                    quad[1].mul(scale),
                    quad[2].mul(scale),
                    quad[3].mul(scale),
                ],
            );
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let (rs, rt) = (TapRule::new(ws), TapRule::new(wt));
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let (Some(xs), Some(ys)) = (nearest_tap4_pot(rs, u.0[q]), nearest_tap4_pot(rt, v.0[q]))
            else {
                sample_u8_nearest_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
                return;
            };
            let offsets = nearest_offsets(xs, ys, shift, mask);
            let mut px = [Lane4::zero(); 4];
            for l in 0..4 {
                px[l] = fetch_u8_lane(pix, offsets[l]);
            }
            let quad = Lane4::transpose4(px);
            write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
        }
    }
}

/// Cold per-quad fallback for the nearest POT batch, writing each active quad whole.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_pot_4quads_short(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    // The general nearest kernel keeps the exact scalar wrap for non-finite or huge UVs.
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let color = sample_u8_nearest_quad(
            pixels,
            w as usize,
            ws.axis(),
            wt.axis(),
            u.0[q].to_f32s(),
            v.0[q].to_f32s(),
            w,
            h,
        );
        write_quad_into(out, q, color);
    }
}

/// Cold per-quad fallback that writes the color into `out` instead of returning an array.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_pot_quad_lane_into(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let color = sample_u8_linear_pot_quad(pixels, w, height, u, v, ws, wt);
    out[0].0[q] = color[0];
    out[1].0[q] = color[1];
    out[2].0[q] = color[2];
    out[3].0[q] = color[3];
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_linear_pot_4quads_short(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    // The per-quad kernel picks the fixed-point blend or the exact scalar wrap itself, so a
    // quad with a non-finite UV cannot drag the rest of the batch onto a different formula.
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        sample_u8_linear_pot_quad_lane_into(pixels, w as usize, h, u.0[q], v.0[q], ws, wt, out, q);
    }
}

/// One U8 sRGB level's pixels and resolved wraps for the sRGB 4-quad kernels.
#[derive(Clone, Copy)]
struct SrgbLevel<'a> {
    pixels: &'a [[u8; 4]],
    w: u32,
    h: u32,
    pot: bool,
    ws: AxisWrap,
    wt: AxisWrap,
}

/// Resolves an sRGB U8 level to the sRGB kernels, or `None` for other storage or a short buffer.
#[inline(always)]
fn srgb_u8_level<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<SrgbLevel<'a>> {
    if !level.is_srgb() {
        return None;
    }
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    let pixels = bytes.as_chunks::<4>().0.get(..count)?;
    Some(SrgbLevel {
        pixels,
        w,
        h,
        pot: w.is_power_of_two() && h.is_power_of_two(),
        ws: axis_wrap(w, state.wrap_s),
        wt: axis_wrap(h, state.wrap_t),
    })
}

/// One sRGB texel from a level's pixel slice as linear RGBA, zero when out of bounds.
#[inline(always)]
fn fetch_srgb_lane(pixels: &[[u8; 4]], index: usize) -> Lane4 {
    match pixels.get(index) {
        Some(px) => srgb_u8_to_lane4(*px),
        None => Lane4::zero(),
    }
}

/// Bilinear taps for one sRGB axis, matching scalar `wrap_coord` bit for bit.
#[inline(always)]
fn srgb_axis_taps(wrap: AxisWrap, c: Lane4, size: u32) -> QuadAxis {
    // The POT-mirror fast path can shift the fraction when both taps coincide; the exact
    // path keeps the scalar `wrap_coord` fraction and result.
    if matches!(wrap, AxisWrap::Mirror(_)) {
        axis_taps_4_exact(wrap, c.to_f32s(), size)
    } else {
        match fast_taps_axis(wrap, c) {
            Some(taps) => taps,
            None => axis_taps_4_exact(wrap, c.to_f32s(), size),
        }
    }
}

/// One horizontal sRGB lerp; the order matches `blend_rgba_splat` bit for bit.
#[inline(always)]
fn srgb_blend_horizontal(c00: Lane4, c10: Lane4, fx: Lane4) -> Lane4 {
    c00.add(c10.sub(c00).mul(fx))
}

/// Blends one lane of four already-decoded sRGB corners.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn srgb_blend_corners<const L: usize>(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
) -> Lane4 {
    blend_rgba_splat(c00, c10, c01, c11, splat_lane4(fx, L), splat_lane4(fy, L))
}

/// All four lanes of four shared sRGB corners, hoisting the horizontal differences.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn srgb_blend_uniform_corners(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
) -> [Lane4; 4] {
    let dx0 = c10.sub(c00);
    let dx1 = c11.sub(c01);
    let lane = |l: usize| {
        let fxl = splat_lane4(fx, l);
        let fyl = splat_lane4(fy, l);
        let top = c00.add(dx0.mul(fxl));
        let bot = c01.add(dx1.mul(fxl));
        top.add(bot.sub(top).mul(fyl))
    };
    Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)])
}

/// One NPOT sRGB linear lane from four corner indices.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_lane_npot(
    pixels: &[[u8; 4]],
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    fx: Lane4,
    fy: Lane4,
    l: usize,
) -> Lane4 {
    blend_rgba_splat(
        fetch_srgb_lane(pixels, a),
        fetch_srgb_lane(pixels, b),
        fetch_srgb_lane(pixels, c),
        fetch_srgb_lane(pixels, d),
        splat_lane4(fx, l),
        splat_lane4(fy, l),
    )
}

/// POT sRGB quad whose top and bottom lanes share X taps and whose rows are uniform;
/// decodes each column's four corners once and blends both lanes of that column.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_pot_two_columns(
    pixels: &[[u8; 4]],
    mask: usize,
    r0: usize,
    r1: usize,
    x0: v128,
    x1: v128,
    fx: Lane4,
    fy: Lane4,
) -> [Lane4; 4] {
    let (xa0, xa1) = (tap_lane::<0>(x0), tap_lane::<0>(x1));
    let (xb0, xb1) = (tap_lane::<1>(x0), tap_lane::<1>(x1));
    let left = (
        srgb_u8_to_lane4(pixels[(r0 | xa0) & mask]),
        srgb_u8_to_lane4(pixels[(r0 | xa1) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xa0) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xa1) & mask]),
    );
    let lane0 = srgb_blend_corners::<0>(left.0, left.1, left.2, left.3, fx, fy);
    let lane2 = srgb_blend_corners::<2>(left.0, left.1, left.2, left.3, fx, fy);
    let right = (
        srgb_u8_to_lane4(pixels[(r0 | xb0) & mask]),
        srgb_u8_to_lane4(pixels[(r0 | xb1) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xb0) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xb1) & mask]),
    );
    Lane4::transpose4([
        lane0,
        srgb_blend_corners::<1>(right.0, right.1, right.2, right.3, fx, fy),
        lane2,
        srgb_blend_corners::<3>(right.0, right.1, right.2, right.3, fx, fy),
    ])
}

/// General 4-lane POT sRGB decode, kept out of line so the plain batch keeps its fast
/// path compact; one lane at a time keeps this body spill-free.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_pot_general(
    pixels: &[[u8; 4]],
    i00: Tap4,
    i10: Tap4,
    i01: Tap4,
    i11: Tap4,
    fx: Lane4,
    fy: Lane4,
) -> [Lane4; 4] {
    let Some(mask) = pixels.len().checked_sub(1) else {
        return [Lane4::zero(); 4];
    };
    let (a, b, c, d) = (
        tap_array(i00),
        tap_array(i10),
        tap_array(i01),
        tap_array(i11),
    );
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        let fx = Lane4::splat_f32(fxs[l]);
        let top = srgb_blend_horizontal(
            srgb_u8_to_lane4(pixels[a[l] & mask]),
            srgb_u8_to_lane4(pixels[b[l] & mask]),
            fx,
        );
        let bot = srgb_blend_horizontal(
            srgb_u8_to_lane4(pixels[c[l] & mask]),
            srgb_u8_to_lane4(pixels[d[l] & mask]),
            fx,
        );
        lanes[l] = top.add(bot.sub(top).mul(Lane4::splat_f32(fys[l])));
    }
    Lane4::transpose4(lanes)
}

/// Bilinear sRGB blend of one POT quad from its resolved axis taps.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_pot_color(level: &SrgbLevel<'_>, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return [Lane4::zero(); 4];
    }
    let (fx, fy) = (x.2, y.2);
    let mask = pixels.len() - 1;
    let shift = level.w.trailing_zeros();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (i00, i10, i01, i11) = {
        let r0 = i32x4_shl(y.0, shift);
        let r1 = i32x4_shl(y.1, shift);
        (
            v128_or(r0, x.0),
            v128_or(r0, x.1),
            v128_or(r1, x.0),
            v128_or(r1, x.1),
        )
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let (i00, i10, i01, i11) = {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let offsets = |ys: [usize; 4], xs: [usize; 4]| {
            [
                ((ys[0] << shift) | xs[0]) & mask,
                ((ys[1] << shift) | xs[1]) & mask,
                ((ys[2] << shift) | xs[2]) & mask,
                ((ys[3] << shift) | xs[3]) & mask,
            ]
        };
        (
            offsets(y0, x0),
            offsets(y0, x1),
            offsets(y1, x0),
            offsets(y1, x1),
        )
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Magnified quads share corner texels across lanes; decode each shared corner once.
        let rows_same = rows_uniform(y.0, y.1);
        if x_taps_uniform(x.0, x.1) {
            if rows_same {
                let c00 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i00) & mask]);
                let c10 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i10) & mask]);
                let c01 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i01) & mask]);
                let c11 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i11) & mask]);
                return srgb_blend_uniform_corners(c00, c10, c01, c11, fx, fy);
            }
            if rows_paired(y.0, y.1) {
                let top = (
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i00) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i10) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i01) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i11) & mask]),
                );
                let bot = (
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i00) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i10) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i01) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i11) & mask]),
                );
                return Lane4::transpose4([
                    srgb_blend_corners::<0>(top.0, top.1, top.2, top.3, fx, fy),
                    srgb_blend_corners::<1>(top.0, top.1, top.2, top.3, fx, fy),
                    srgb_blend_corners::<2>(bot.0, bot.1, bot.2, bot.3, fx, fy),
                    srgb_blend_corners::<3>(bot.0, bot.1, bot.2, bot.3, fx, fy),
                ]);
            }
        }
        if rows_same && x_pairs_uniform(x.0, x.1) {
            let (r0, r1) = (tap_lane::<0>(y.0) << shift, tap_lane::<0>(y.1) << shift);
            return srgb_linear_pot_two_columns(pixels, mask, r0, r1, x.0, x.1, fx, fy);
        }
    }
    srgb_linear_pot_general(pixels, i00, i10, i01, i11, fx, fy)
}

/// Outlined [`srgb_linear_pot_color`] written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_pot_color_into(
    level: &SrgbLevel<'_>,
    x: QuadAxis,
    y: QuadAxis,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(out, q, srgb_linear_pot_color(level, x, y));
}

/// Bilinear sRGB blend of one NPOT quad from its resolved axis taps.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_npot_color(level: &SrgbLevel<'_>, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return [Lane4::zero(); 4];
    }
    let (fx, fy) = (x.2, y.2);
    let row = level.w as usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (i00, i10, i01, i11) = {
        let wv = i32x4_splat(row as i32);
        let r0 = i32x4_mul(y.0, wv);
        let r1 = i32x4_mul(y.1, wv);
        (
            tap_array(i32x4_add(r0, x.0)),
            tap_array(i32x4_add(r0, x.1)),
            tap_array(i32x4_add(r1, x.0)),
            tap_array(i32x4_add(r1, x.1)),
        )
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let (i00, i10, i01, i11) = {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let offsets = |ys: [usize; 4], xs: [usize; 4]| {
            [
                ys[0] * row + xs[0],
                ys[1] * row + xs[1],
                ys[2] * row + xs[2],
                ys[3] * row + xs[3],
            ]
        };
        (
            offsets(y0, x0),
            offsets(y0, x1),
            offsets(y1, x0),
            offsets(y1, x1),
        )
    };
    let [a0, a1, a2, a3] = i00;
    let [b0, b1, b2, b3] = i10;
    let [c0, c1, c2, c3] = i01;
    let [d0, d1, d2, d3] = i11;
    Lane4::transpose4([
        srgb_linear_lane_npot(pixels, a0, b0, c0, d0, fx, fy, 0),
        srgb_linear_lane_npot(pixels, a1, b1, c1, d1, fx, fy, 1),
        srgb_linear_lane_npot(pixels, a2, b2, c2, d2, fx, fy, 2),
        srgb_linear_lane_npot(pixels, a3, b3, c3, d3, fx, fy, 3),
    ])
}

/// Bilinear sRGB blend of one quad from its resolved axis taps.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_quad_taps(level: &SrgbLevel<'_>, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    if level.pot {
        srgb_linear_pot_color(level, x, y)
    } else {
        srgb_linear_npot_color(level, x, y)
    }
}

/// Cold per-quad fallback for sRGB linear coords past the vector tap range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_quad_exact_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let x = axis_taps_4_exact(level.ws, u.to_f32s(), level.w);
    let y = axis_taps_4_exact(level.wt, v.to_f32s(), level.h);
    let color = srgb_linear_quad_taps(level, x, y);
    write_quad_into(out, q, color);
}

/// Bilinear sRGB sample of one quad: decode taps to linear, blend in f32, transpose once.
#[inline(always)]
fn srgb_linear_quad(level: &SrgbLevel<'_>, u: Lane4, v: Lane4) -> [Lane4; 4] {
    let x = srgb_axis_taps(level.ws, u, level.w);
    let y = srgb_axis_taps(level.wt, v, level.h);
    srgb_linear_quad_taps(level, x, y)
}

/// Cold mirrored POT sRGB quad written straight into `out[q]`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_pot_mirror_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let x = srgb_axis_taps(level.ws, u, level.w);
    let y = srgb_axis_taps(level.wt, v, level.h);
    write_quad_into(out, q, srgb_linear_pot_color(level, x, y));
}

/// Bilinear sRGB POT quad written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_pot_quad_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if let (Some((xr, xb)), Some((yr, yb))) = (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
    {
        if let Some((x, y)) = fast_taps_pot_pair_dyn(xb, yb, xr, yr, u, v) {
            write_quad_into(out, q, srgb_linear_pot_color(level, x, y));
            return;
        }
        srgb_linear_quad_exact_into(level, u, v, out, q);
        return;
    }
    srgb_linear_pot_mirror_into(level, u, v, out, q);
}

/// Cold mirrored NPOT sRGB quad written straight into `out[q]`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_npot_mirror_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let x = srgb_axis_taps(level.ws, u, level.w);
    let y = srgb_axis_taps(level.wt, v, level.h);
    write_quad_into(out, q, srgb_linear_npot_color(level, x, y));
}

/// Bilinear sRGB NPOT quad written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_npot_quad_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if matches!(level.ws, AxisWrap::Mirror(_)) || matches!(level.wt, AxisWrap::Mirror(_)) {
        srgb_linear_npot_mirror_into(level, u, v, out, q);
        return;
    }
    if let (Some(x), Some(y)) = (fast_taps_axis(level.ws, u), fast_taps_axis(level.wt, v)) {
        write_quad_into(out, q, srgb_linear_npot_color(level, x, y));
        return;
    }
    srgb_linear_quad_exact_into(level, u, v, out, q);
}

/// Nearest sRGB sample of one quad: decode the four taps to linear, transpose once.
#[inline(always)]
fn srgb_nearest_color(level: &SrgbLevel<'_>, u: Lane4, v: Lane4) -> [Lane4; 4] {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return [Lane4::zero(); 4];
    }
    let xs = match nearest_rule_4(TapRule::from_axis(level.ws), u) {
        Some(taps) => taps,
        None => tap4_from_array(nearest_tap_4_exact(level.ws, u.to_f32s(), level.w)),
    };
    let ys = match nearest_rule_4(TapRule::from_axis(level.wt), v) {
        Some(taps) => taps,
        None => tap4_from_array(nearest_tap_4_exact(level.wt, v.to_f32s(), level.h)),
    };
    if level.pot {
        let mask = pixels.len() - 1;
        let shift = level.w.trailing_zeros();
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let offsets = tap_array(v128_or(i32x4_shl(ys, shift), xs));
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        let offsets = core::array::from_fn(|l| ((ys[l] << shift) | xs[l]) & mask);
        let [o0, o1, o2, o3] = offsets;
        Lane4::transpose4([
            srgb_u8_to_lane4(pixels[o0 & mask]),
            srgb_u8_to_lane4(pixels[o1 & mask]),
            srgb_u8_to_lane4(pixels[o2 & mask]),
            srgb_u8_to_lane4(pixels[o3 & mask]),
        ])
    } else {
        let row = level.w as usize;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let offsets = tap_array(i32x4_add(i32x4_mul(ys, i32x4_splat(row as i32)), xs));
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        let offsets = core::array::from_fn(|l| ys[l] * row + xs[l]);
        let [o0, o1, o2, o3] = offsets;
        Lane4::transpose4([
            fetch_srgb_lane(pixels, o0),
            fetch_srgb_lane(pixels, o1),
            fetch_srgb_lane(pixels, o2),
            fetch_srgb_lane(pixels, o3),
        ])
    }
}

/// Nearest sRGB quad written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn srgb_nearest_quad_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(out, q, srgb_nearest_color(level, u, v));
}

/// One quad's linear sRGB color from a resolved level.
#[inline(always)]
fn srgb_level_quad(level: &SrgbLevel<'_>, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
    match filter {
        FilterMode::Linear => srgb_linear_quad(level, u, v),
        FilterMode::Nearest => srgb_nearest_color(level, u, v),
    }
}

/// One quad's sRGB color from a resolved level, written straight into `out[q]`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn srgb_level_quad_into(
    level: &SrgbLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    match filter {
        FilterMode::Linear if level.pot => srgb_linear_pot_quad_into(level, u, v, out, q),
        FilterMode::Linear => srgb_linear_npot_quad_into(level, u, v, out, q),
        FilterMode::Nearest => srgb_nearest_quad_into(level, u, v, out, q),
    }
}

/// One quad's linear sRGB color from a resolved level, written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_srgb_u8_level_quad_into(
    level: &SrgbLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    srgb_level_quad_into(level, filter, u, v, out, q);
}

/// Samples one resolved sRGB U8 level for every active quad with `filter`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_srgb_level_4quads(
    level: &SrgbLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    if filter == FilterMode::Linear {
        if level.pot {
            if let (Some((xr, xb)), Some((yr, yb))) =
                (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
            {
                match (xr, yr) {
                    (true, true) => sample_srgb_linear_pot_4quads_plain::<true, true>(
                        level, xb, yb, u, v, qm, out,
                    ),
                    (true, false) => sample_srgb_linear_pot_4quads_plain::<true, false>(
                        level, xb, yb, u, v, qm, out,
                    ),
                    (false, true) => sample_srgb_linear_pot_4quads_plain::<false, true>(
                        level, xb, yb, u, v, qm, out,
                    ),
                    (false, false) => sample_srgb_linear_pot_4quads_plain::<false, false>(
                        level, xb, yb, u, v, qm, out,
                    ),
                }
                return;
            }
        }
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            if level.pot {
                srgb_linear_pot_quad_into(level, u.0[q], v.0[q], out, q);
            } else {
                srgb_linear_npot_quad_into(level, u.0[q], v.0[q], out, q);
            }
        }
    } else {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            srgb_nearest_quad_into(level, u.0[q], v.0[q], out, q);
        }
    }
}

/// Samples one sRGB U8 level for every active quad with `filter`; false for other storage.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_srgb_u8_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(level) = srgb_u8_level(level, state) else {
        return false;
    };
    sample_srgb_level_4quads(&level, filter, u, v, qm, out);
    true
}

/// Cold divergent-level arm of [`sample_2d_mip_srgb_16`]; false hands off to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_mip_srgb_16_divergent(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    frac: Lane4,
    out: &mut [Lane16; 4],
) -> bool {
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let Some(low) = levels.get(key.1).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        let high = if key.1 == key.2 {
            None
        } else {
            match levels.get(key.2).and_then(|l| srgb_u8_level(l, state)) {
                Some(high) => Some(high),
                None => return false,
            }
        };
        for q in 0..4 {
            if group & (1 << q) == 0 {
                continue;
            }
            let Some(high) = &high else {
                sample_srgb_u8_level_quad_into(&low, key.0, u.0[q], v.0[q], out, q);
                continue;
            };
            let f = Lane4::splat_f32(lane_f32(frac, q));
            let a = srgb_level_quad(&low, key.0, u.0[q], v.0[q]);
            let b = srgb_level_quad(high, key.0, u.0[q], v.0[q]);
            write_lerp_into(out, q, a, b, f);
        }
    }
    true
}

/// Mipmapped sRGB U8 sampling for all four quads; false when a level needs the scalar path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_mip_srgb_16(
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = base;
    if qm == 0 {
        return true;
    }
    let max = levels.len().saturating_sub(1);
    // One rho per active quad, so the LOD vector is built once for the whole batch.
    let mag_rho_sq = state.mag_rho_sq();
    let (w_f, h_f) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
    let mut magnified = state.min_lod <= 0.0;
    let (mut r0, mut r1, mut r2, mut r3) = (1.0f32, 1.0f32, 1.0f32, 1.0f32);
    if qm & 1 != 0 {
        let r = quad_rho_sq_scaled(u.0[0], v.0[0], w_f, h_f);
        r0 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 2 != 0 {
        let r = quad_rho_sq_scaled(u.0[1], v.0[1], w_f, h_f);
        r1 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 4 != 0 {
        let r = quad_rho_sq_scaled(u.0[2], v.0[2], w_f, h_f);
        r2 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 8 != 0 {
        let r = quad_rho_sq_scaled(u.0[3], v.0[3], w_f, h_f);
        r3 = r;
        magnified &= r <= mag_rho_sq;
    }
    if magnified {
        let Some(level) = levels.first().and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        sample_srgb_level_4quads(&level, state.mag_filter, u, v, qm, out);
        return true;
    }
    let lod = quad_log2(Lane4::from_f32s(r0, r1, r2, r3))
        .mul(Lane4::splat_f32(0.5))
        .add(Lane4::splat_f32(state.lod_bias))
        .max(Lane4::splat_f32(state.min_lod))
        .min(Lane4::splat_f32(state.max_lod))
        // `f32::MAX` keeps an infinite rho finite, as the scalar `fast_log2_f32` did.
        .min(Lane4::splat_f32(f32::MAX));
    let (lo, hi, frac) = mip_levels_4(lod, state.mip_filter, max);
    // `lod <= 0` (or a non-finite one) selects the mag filter, as `sample_levels_quad` does.
    let mag_bits = mag_bits_4(lod);
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = uniform_mip_plan(qm, lo, hi, mag_bits, first, low_level, high_level, state);
    if !uniform {
        return sample_2d_mip_srgb_16_divergent(
            levels, state, u, v, qm, lo, hi, mag_bits, frac, out,
        );
    }
    let Some(low) = levels.get(low_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    if low_level == high_level {
        sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
        return true;
    }
    let Some(high) = levels.get(high_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
    let mut high_out = [Lane16::zero(); 4];
    sample_srgb_level_4quads(&high, only_filter, u, v, qm, &mut high_out);
    blend_level_batches_into(out, &high_out, qm, frac);
    true
}

/// Cold divergent-level arm of [`sample_2d_lod_srgb_16`]; false hands off to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_srgb_16_divergent(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    max: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let Some(low) = levels.get(key.1).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        let high = if key.1 == key.2 {
            None
        } else {
            match levels.get(key.2).and_then(|l| srgb_u8_level(l, state)) {
                Some(high) => Some(high),
                None => return false,
            }
        };
        for q in 0..4 {
            if group & (1 << q) == 0 {
                continue;
            }
            let Some(high) = &high else {
                sample_srgb_u8_level_quad_into(&low, key.0, u.0[q], v.0[q], out, q);
                continue;
            };
            let f = lod_quad_frac(lod.0[q], key.1, state, max as f32);
            let a = srgb_level_quad(&low, key.0, u.0[q], v.0[q]);
            let b = srgb_level_quad(high, key.0, u.0[q], v.0[q]);
            write_lerp_into(out, q, a, b, f);
        }
    }
    true
}

/// Fast 16-wide explicit-LOD sRGB U8 path; false hands the batch to the per-lane sampler.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_lod_srgb_16(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    if qm == 0 {
        return true;
    }
    let max = levels.len().saturating_sub(1);
    // POM and steep-POM fetch at `lod <= 0`: one mag-filtered level-0 kernel for the batch.
    if state.base_level == 0 && state.min_lod <= 0.0 && lod_le_zero(lod, qm) {
        let Some(level) = levels.first().and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        sample_srgb_level_4quads(&level, state.mag_filter, u, v, qm, out);
        return true;
    }
    // A uniform positive integer LOD is one level in every mip mode, so it needs no blend.
    if state.mip_filter != MipFilterMode::None {
        if let Some(idx) = uniform_integer_lod(lod, qm, state, max) {
            let Some(level) = levels.get(idx).and_then(|l| srgb_u8_level(l, state)) else {
                return false;
            };
            sample_srgb_level_4quads(&level, state.min_filter, u, v, qm, out);
            return true;
        }
    }
    let Some((lo, hi, mag_bits)) = lod_plan_4quads(lod, state.mip_filter, state, max, qm) else {
        return false;
    };
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = same_level_plan(
        qm,
        0,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        1,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        2,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        3,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    );
    if !uniform {
        return sample_2d_lod_srgb_16_divergent(
            levels, state, u, v, lod, qm, lo, hi, mag_bits, max, out,
        );
    }
    let Some(low) = levels.get(low_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    if low_level == high_level {
        sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
        return true;
    }
    let Some(high) = levels.get(high_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let f = lod_quad_frac(lod.0[q], low_level, state, max as f32);
        let a = quad_color(out, q);
        srgb_level_quad_into(&high, only_filter, u.0[q], v.0[q], out, q);
        write_lerp_into_self(out, q, a, f);
    }
    true
}

/// A packed opaque texel source: `Rgb8`'s three bytes or `Rgb565`'s one word per texel.
trait PackedTexel: Copy {
    /// One texel as the `[r, g, b, 255]` little-endian word the RGBA8 kernels blend.
    fn load_rgba8(&self, index: usize) -> u32;
}

/// `Rgb8` payload: three bytes per texel plus the trailing pad byte `pack_decoded` keeps.
#[derive(Clone, Copy)]
struct Rgb8Slice<'a>(&'a [u8]);

impl PackedTexel for Rgb8Slice<'_> {
    #[inline(always)]
    fn load_rgba8(&self, index: usize) -> u32 {
        let base = index * 3;
        // The pad byte keeps the fourth read in range for every texel of a whole payload.
        match self.0.get(base..base + 4) {
            Some(s) => u32::from_le_bytes([s[0], s[1], s[2], 0xff]),
            None => 0,
        }
    }
}

/// `Rgb565` payload, expanded through the same bit replication `read_texel_fmt` uses.
#[derive(Clone, Copy)]
struct Rgb565Slice<'a>(&'a [u16]);

impl PackedTexel for Rgb565Slice<'_> {
    #[inline(always)]
    fn load_rgba8(&self, index: usize) -> u32 {
        match self.0.get(index) {
            Some(&v) => u32::from_le_bytes([expand565_r(v), expand565_g(v), expand565_b(v), 0xff]),
            None => 0,
        }
    }
}

/// Reads one packed texel at an index inside the level as unnormalized `0..=255` lanes.
#[inline(always)]
fn packed_lane_at<T: PackedTexel>(src: T, index: usize) -> Lane4 {
    Lane4::from_u8x4(src.load_rgba8(index).to_le_bytes())
}

/// Gathers the four masked tap words of one quad from a packed POT level.
#[inline(always)]
fn packed_masked_taps<T: PackedTexel>(
    src: T,
    w_shift: u32,
    mask: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    let (x0, x1, _) = x;
    let (y0, y1, _) = y;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Same index math as `masked_taps`: the scalar `& mask` proves each gather in bounds.
        let row0 = i32x4_shl(y0, w_shift);
        let row1 = i32x4_shl(y1, w_shift);
        let idx00 = tap_array(v128_or(row0, x0)).map(|i| i & mask);
        let idx10 = tap_array(v128_or(row0, x1)).map(|i| i & mask);
        let idx01 = tap_array(v128_or(row1, x0)).map(|i| i & mask);
        let idx11 = tap_array(v128_or(row1, x1)).map(|i| i & mask);
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            out.0[l] = src.load_rgba8(idx00[l]);
            out.1[l] = src.load_rgba8(idx10[l]);
            out.2[l] = src.load_rgba8(idx01[l]);
            out.3[l] = src.load_rgba8(idx11[l]);
        }
        out
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let (x0, x1) = (tap_array(x0), tap_array(x1));
        let (y0, y1) = (tap_array(y0), tap_array(y1));
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            let r0 = (y0[l] << w_shift) & mask;
            let r1 = (y1[l] << w_shift) & mask;
            out.0[l] = src.load_rgba8((r0 | x0[l]) & mask);
            out.1[l] = src.load_rgba8((r0 | x1[l]) & mask);
            out.2[l] = src.load_rgba8((r1 | x0[l]) & mask);
            out.3[l] = src.load_rgba8((r1 | x1[l]) & mask);
        }
        out
    }
}

/// Gathers the four tap words of one quad at `row * w + col` from a packed NPOT level.
#[inline(always)]
fn packed_row_taps<T: PackedTexel>(
    src: T,
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Mirrors `row_taps`: two multiplies and two adds replace 16 scalar products.
        let ws = i32x4_splat(w as i32);
        let row0 = i32x4_mul(y.0, ws);
        let row1 = i32x4_mul(y.1, ws);
        let idx00 = tap_array(i32x4_add(row0, x.0));
        let idx10 = tap_array(i32x4_add(row0, x.1));
        let idx01 = tap_array(i32x4_add(row1, x.0));
        let idx11 = tap_array(i32x4_add(row1, x.1));
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            out.0[l] = src.load_rgba8(idx00[l]);
            out.1[l] = src.load_rgba8(idx10[l]);
            out.2[l] = src.load_rgba8(idx01[l]);
            out.3[l] = src.load_rgba8(idx11[l]);
        }
        out
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            let (r0, r1) = (y0[l] * w, y1[l] * w);
            out.0[l] = src.load_rgba8(r0 + x0[l]);
            out.1[l] = src.load_rgba8(r0 + x1[l]);
            out.2[l] = src.load_rgba8(r1 + x0[l]);
            out.3[l] = src.load_rgba8(r1 + x1[l]);
        }
        out
    }
}

/// `blend_quad_masked` over a packed POT level, on the same TMU kernel.
#[inline(always)]
fn packed_blend_masked<T: PackedTexel>(
    src: T,
    w_shift: u32,
    mask: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_masked_taps(src, w_shift, mask, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `packed_blend_masked` writing quad `q` straight into `out`, with no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_blend_masked_into<T: PackedTexel>(
    out: &mut [Lane16; 4],
    q: usize,
    src: T,
    w_shift: u32,
    mask: usize,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_masked_taps(src, w_shift, mask, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// `blend_quad_npot` over a packed NPOT level, on the same TMU kernel.
#[inline(always)]
fn packed_blend_npot<T: PackedTexel>(src: T, w: usize, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_row_taps(src, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `packed_blend_npot` writing quad `q` straight into `out`, with no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_blend_npot_into<T: PackedTexel>(
    out: &mut [Lane16; 4],
    q: usize,
    src: T,
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_row_taps(src, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// Cold linear quad for a packed level: the f32 blend `sample_u8_general` uses.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_general<T: PackedTexel>(
    src: T,
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let (x, y) = (axis_taps_4(ws, us, width), axis_taps_4(wt, vs, height));
    let (x0, x1, fx) = (tap_array(x.0), tap_array(x.1), x.2.to_f32s());
    let (y0, y1, fy) = (tap_array(y.0), tap_array(y.1), y.2.to_f32s());
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| {
        let (r0, r1) = (y0[l] * w, y1[l] * w);
        blend_rgba(
            packed_lane_at(src, r0 + x0[l]),
            packed_lane_at(src, r0 + x1[l]),
            packed_lane_at(src, r1 + x0[l]),
            packed_lane_at(src, r1 + x1[l]),
            fx[l],
            fy[l],
        )
    };
    let px = Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)]);
    core::array::from_fn(|c| px[c].mul(scale))
}

/// One quad's linear color from a packed POT level, on the batch's TMU leaf kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_linear_pot_quad<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    match (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) {
        (Some(x), Some(y)) if count != 0 => {
            packed_blend_masked(src, w.trailing_zeros(), count - 1, x, y)
        }
        _ => packed_general(
            src,
            w,
            ws.axis(),
            wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            ws.size(),
            wt.size(),
        ),
    }
}

/// `packed_linear_pot_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_linear_pot_quad_into<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(out, q, packed_linear_pot_quad(src, w, height, u, v, ws, wt));
}

/// One quad's linear color from a packed NPOT level, on the same TMU leaf kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_linear_npot_quad<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) if count != 0 => packed_blend_npot(src, w, x, y),
        _ => packed_general(src, w, ws, wt, u.to_f32s(), v.to_f32s(), w as u32, height),
    }
}

/// `packed_linear_npot_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_linear_npot_quad_into<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(
        out,
        q,
        packed_linear_npot_quad(src, w, height, u, v, ws, wt),
    );
}

/// One quad's nearest color from a packed level; `nearest_tap_4` keeps the exact wrap.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_nearest_quad<T: PackedTexel>(
    src: T,
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let xs = nearest_tap_4(ws, us, width);
    let ys = nearest_tap_4(wt, vs, height);
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| packed_lane_at(src, ys[l] * w + xs[l]).mul(scale);
    Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)])
}

/// `packed_nearest_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_nearest_quad_into<T: PackedTexel>(
    src: T,
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(
        out,
        q,
        packed_nearest_quad(src, w, ws, wt, us, vs, width, height),
    );
}

/// 16-wide linear batch for a packed POT level, on the RGBA8 TMU kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_linear_pot_4quads<T: PackedTexel>(
    level: &PackedPot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let shift = level.w.trailing_zeros();
    let mask = (level.w as usize) * (level.h as usize) - 1;
    // Both wrap rules are classified once per batch, so the loop only computes taps.
    let (rs, rt) = (TapRule::new(level.ws), TapRule::new(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_pot(rs, u.0[q]), fast_taps_pot(rt, v.0[q])) else {
            packed_linear_pot_quad_into(
                level.src,
                level.w as usize,
                level.h,
                u.0[q],
                v.0[q],
                level.ws,
                level.wt,
                out,
                q,
            );
            continue;
        };
        packed_blend_masked_into(out, q, level.src, shift, mask, x, y);
    }
}

/// 16-wide nearest batch for a packed POT level: one masked gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_nearest_pot_4quads<T: PackedTexel>(
    level: &PackedPot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let shift = level.w.trailing_zeros();
    let mask = (level.w as usize) * (level.h as usize) - 1;
    let scale = Lane4::splat_f32(INV_255);
    let (rs, rt) = (TapRule::new(level.ws), TapRule::new(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (nearest_tap4_pot(rs, u.0[q]), nearest_tap4_pot(rt, v.0[q]))
        else {
            packed_nearest_quad_into(
                level.src,
                level.w as usize,
                level.ws.axis(),
                level.wt.axis(),
                u.0[q].to_f32s(),
                v.0[q].to_f32s(),
                level.w,
                level.h,
                out,
                q,
            );
            continue;
        };
        let offsets = nearest_offsets(xs, ys, shift, mask);
        let mut px = [Lane4::zero(); 4];
        for l in 0..4 {
            px[l] = packed_lane_at(level.src, offsets[l]);
        }
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
}

/// 16-wide linear batch for a packed NPOT level, on the same TMU kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_linear_npot_4quads<T: PackedTexel>(
    level: &PackedNpot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_rule(rs, u.0[q]), fast_taps_rule(rt, v.0[q])) else {
            packed_linear_npot_quad_into(
                level.src,
                level.w as usize,
                level.h,
                u.0[q],
                v.0[q],
                level.ws,
                level.wt,
                out,
                q,
            );
            continue;
        };
        packed_blend_npot_into(out, q, level.src, level.w as usize, x, y);
    }
}

/// 16-wide nearest batch for a packed NPOT level: one row-major gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_nearest_npot_4quads<T: PackedTexel>(
    level: &PackedNpot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let row = level.w as usize;
    let scale = Lane4::splat_f32(INV_255);
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (nearest_rule_4(rs, u.0[q]), nearest_rule_4(rt, v.0[q])) else {
            packed_nearest_quad_into(
                level.src,
                row,
                level.ws,
                level.wt,
                u.0[q].to_f32s(),
                v.0[q].to_f32s(),
                level.w,
                level.h,
                out,
                q,
            );
            continue;
        };
        let (xs, ys) = (tap_array(xs), tap_array(ys));
        let mut px = [Lane4::zero(); 4];
        for l in 0..4 {
            px[l] = packed_lane_at(level.src, ys[l] * row + xs[l]);
        }
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
}

/// A packed POT level: shift/mask gathers on the same fast wraps the U8 kernels use.
#[derive(Clone, Copy)]
struct PackedPot<T: PackedTexel> {
    src: T,
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
}

impl<T: PackedTexel> PackedPot<T> {
    #[inline(always)]
    fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_linear_pot_quad(self.src, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    #[inline(always)]
    fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        packed_linear_pot_quad_into(
            self.src,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    #[inline(always)]
    fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_nearest_quad(
            self.src,
            self.w as usize,
            self.ws.axis(),
            self.wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    #[inline(always)]
    fn quads(&self, filter: FilterMode, u: &Lane16, v: &Lane16, qm: u8, out: &mut [Lane16; 4]) {
        match filter {
            FilterMode::Linear => packed_linear_pot_4quads(self, u, v, qm, out),
            FilterMode::Nearest => packed_nearest_pot_4quads(self, u, v, qm, out),
        }
    }
}

/// A packed NPOT level: row-major gathers with the exact wrap rules.
#[derive(Clone, Copy)]
struct PackedNpot<T: PackedTexel> {
    src: T,
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
}

impl<T: PackedTexel> PackedNpot<T> {
    #[inline(always)]
    fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_linear_npot_quad(self.src, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    #[inline(always)]
    fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        packed_linear_npot_quad_into(
            self.src,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    #[inline(always)]
    fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_nearest_quad(
            self.src,
            self.w as usize,
            self.ws,
            self.wt,
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    #[inline(always)]
    fn quads(&self, filter: FilterMode, u: &Lane16, v: &Lane16, qm: u8, out: &mut [Lane16; 4]) {
        match filter {
            FilterMode::Linear => packed_linear_npot_4quads(self, u, v, qm, out),
            FilterMode::Nearest => packed_nearest_npot_4quads(self, u, v, qm, out),
        }
    }
}

/// A packed opaque level, dispatching the POT and NPOT gathers behind one API.
#[derive(Clone, Copy)]
enum PackedLevel<'a> {
    Pot8(PackedPot<Rgb8Slice<'a>>),
    Npot8(PackedNpot<Rgb8Slice<'a>>),
    Pot565(PackedPot<Rgb565Slice<'a>>),
    Npot565(PackedNpot<Rgb565Slice<'a>>),
}

impl PackedLevel<'_> {
    /// Which gather this level uses, for the 16-wide entry points.
    #[inline(always)]
    fn kind(&self) -> GatherKind {
        match self {
            Self::Pot8(_) | Self::Pot565(_) => GatherKind::Pot,
            Self::Npot8(_) | Self::Npot565(_) => GatherKind::Npot,
        }
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match (self, filter) {
            (Self::Pot8(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Pot8(p), FilterMode::Nearest) => p.nearest(u, v),
            (Self::Npot8(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Npot8(p), FilterMode::Nearest) => p.nearest(u, v),
            (Self::Pot565(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Pot565(p), FilterMode::Nearest) => p.nearest(u, v),
            (Self::Npot565(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Npot565(p), FilterMode::Nearest) => p.nearest(u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    fn color_into(&self, filter: FilterMode, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        match (self, filter) {
            (Self::Pot8(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            (Self::Npot8(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            (Self::Pot565(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            (Self::Npot565(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            _ => write_quad_into(out, q, self.color(filter, u, v)),
        }
    }

    /// One level's color for every active quad with `filter`.
    #[inline(always)]
    fn quads(&self, filter: FilterMode, u: &Lane16, v: &Lane16, qm: u8, out: &mut [Lane16; 4]) {
        match self {
            Self::Pot8(l) => l.quads(filter, u, v, qm, out),
            Self::Npot8(l) => l.quads(filter, u, v, qm, out),
            Self::Pot565(l) => l.quads(filter, u, v, qm, out),
            Self::Npot565(l) => l.quads(filter, u, v, qm, out),
        }
    }
}

/// Packed-level color for one quad from scalar lane arrays, outlined so the caller keeps
/// no lane vectors live across the packed dispatch.
#[inline(never)]
fn packed_level_color_usvs(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> Option<[Lane4; 4]> {
    let packed = packed_level(level, wrap_s, wrap_t)?;
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    Some(packed.color(filter, u, v))
}

/// `packed_level_color_usvs` writing quad `q` straight into `out`; false when the level is
/// not packed.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_level_color_into_usvs(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some(packed) = packed_level(level, wrap_s, wrap_t) else {
        return false;
    };
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    packed.color_into(filter, u, v, out, q);
    true
}

/// One packed `Rgb8`/`Rgb565` level, or `None` for any other storage, an sRGB tag or a
/// payload shorter than its dimensions. The pad byte keeps the `Rgb8` gathers in range.
#[inline(never)]
fn packed_level<'a>(
    level: &'a MipLevel,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> Option<PackedLevel<'a>> {
    if level.is_srgb() {
        return None;
    }
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return None;
    }
    let count = (w as usize).saturating_mul(h as usize);
    let pot = w.is_power_of_two() && h.is_power_of_two();
    let (ws, wt) = (axis_wrap(w, wrap_s), axis_wrap(h, wrap_t));
    match &level.data {
        TexelData::Rgb8(bytes) if bytes.len() > count.saturating_mul(3) => {
            let src = Rgb8Slice(bytes);
            if pot {
                let (fs, ft) = (FastWrap::new(ws)?, FastWrap::new(wt)?);
                Some(PackedLevel::Pot8(PackedPot {
                    src,
                    w,
                    h,
                    ws: fs,
                    wt: ft,
                }))
            } else {
                Some(PackedLevel::Npot8(PackedNpot { src, w, h, ws, wt }))
            }
        }
        TexelData::Rgb565(words) if words.len() >= count => {
            let src = Rgb565Slice(words);
            if pot {
                let (fs, ft) = (FastWrap::new(ws)?, FastWrap::new(wt)?);
                Some(PackedLevel::Pot565(PackedPot {
                    src,
                    w,
                    h,
                    ws: fs,
                    wt: ft,
                }))
            } else {
                Some(PackedLevel::Npot565(PackedNpot { src, w, h, ws, wt }))
            }
        }
        _ => None,
    }
}

/// Cold linear U8 path for NPOT repeat, mirror, and coordinates past the `i32` range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_general(
    pixels: &[[u8; 4]],
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    blend_quad(
        pixels,
        w,
        axis_taps_4(ws, us, width),
        axis_taps_4(wt, vs, height),
    )
}

/// Nearest-neighbour U8 quad; `nearest_tap_4` keeps the exact scalar wrap for cold modes.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_quad(
    pixels: &[[u8; 4]],
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let xs = nearest_tap_4(ws, us, width);
    let ys = nearest_tap_4(wt, vs, height);
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| fetch_u8_lane(pixels, ys[l] * w + xs[l]).mul(scale);
    Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)])
}

/// Reads one RGBA texel from a 4-byte-chunked buffer as unnormalized `0..=255` lanes.
#[inline(always)]
fn fetch_u8_lane(pixels: &[[u8; 4]], index: usize) -> Lane4 {
    Lane4::from_u8x4(pixels.get(index).copied().unwrap_or([0; 4]))
}

/// Four integer texel indices and the in-bounds lane mask for one quad: the scalar
/// `texelFetch` cast is `as i64` with `0..size` compares, and two unsigned compares over the
/// truncated lanes reproduce it inside `0..size` (`size <= MAX_TEXTURE_DIM`), keeping NaN at
/// index 0 and negatives and `+-inf` out of range.
#[inline(always)]
fn fetch_indices(x: Lane4, y: Lane4, w: usize, h: usize) -> ([usize; 4], Lane4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let ix = crate::math::trunc_i32_bounded_v128(fetch_coord(x).0);
        let iy = crate::math::trunc_i32_bounded_v128(fetch_coord(y).0);
        let inb = v128_and(
            u32x4_lt(ix, u32x4_splat(w as u32)),
            u32x4_lt(iy, u32x4_splat(h as u32)),
        );
        // An out-of-range lane reads texel 0 and is zeroed by `inb` after the gather.
        let idx = v128_and(i32x4_add(i32x4_mul(iy, i32x4_splat(w as i32)), ix), inb);
        (tap_array(idx), Lane4(inb))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let xs = x.to_f32s();
        let ys = y.to_f32s();
        let mut idx = [0usize; 4];
        let mut mask = [0u32; 4];
        for l in 0..4 {
            let (ix, iy) = (xs[l] as i64, ys[l] as i64);
            if ix >= 0 && ix < w as i64 && iy >= 0 && iy < h as i64 {
                idx[l] = iy as usize * w + ix as usize;
                mask[l] = u32::MAX;
            }
        }
        (idx, Lane4(mask))
    }
}

/// One `texelFetch` coordinate made safe for the bounded trunc: NaN becomes 0 (the scalar
/// `as i64` cast maps it there too) and everything else clamps to `-1..=MAX_TEXTURE_DIM`.
/// Both ends are still outside `0..size`, so an out-of-range lane stays out of range. Without
/// `+relaxed-simd` the saturating trunc already handles every one of those lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fetch_coord(c: Lane4) -> Lane4 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        let not_nan = Lane4::select(c.ne(c), Lane4::zero(), c);
        not_nan
            .max(Lane4::splat_f32(-1.0))
            .min(Lane4::splat_f32(MAX_TEXTURE_DIM as f32))
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        c
    }
}

/// Gathers one quad's four RGBA8 words, loading two when each row shares a texel and one
/// when all four agree: a row or column reduction quad then reads two texels, not four.
#[inline(always)]
fn u8_word_clamped(pixels: &[[u8; 4]], index: usize, last: usize) -> u32 {
    u32::from_le_bytes(pixels[index.min(last)])
}

#[inline(always)]
fn gather_u8_words(pixels: &[[u8; 4]], idx: [usize; 4]) -> [u32; 4] {
    // Callers pass a non-empty slice; clamping to its last index gives LLVM a local bound proof.
    let last = pixels.len() - 1;
    if idx[0] == idx[1] && idx[1] == idx[2] && idx[2] == idx[3] {
        let a = u8_word_clamped(pixels, idx[0], last);
        [a, a, a, a]
    } else if idx[0] == idx[1] && idx[2] == idx[3] {
        let a = u8_word_clamped(pixels, idx[0], last);
        let b = u8_word_clamped(pixels, idx[2], last);
        [a, a, b, b]
    } else {
        [
            u8_word_clamped(pixels, idx[0], last),
            u8_word_clamped(pixels, idx[1], last),
            u8_word_clamped(pixels, idx[2], last),
            u8_word_clamped(pixels, idx[3], last),
        ]
    }
}

/// One RGBA8 level's four texels at integer `(x, y)`, `[0, 0, 0, 0]` outside `0..w x 0..h`.
#[inline(always)]
fn texel_fetch_u8_quad(pixels: &[[u8; 4]], w: usize, h: usize, x: Lane4, y: Lane4) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let words = gather_u8_words(pixels, idx);
    let scale = Lane4::splat_f32(INV_255);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Four RGBA8 words become the four channel vectors with one `vpand`/shift each, instead
        // of four `from_u8x4` chains plus an 8-shuffle transpose; the bytes are identical.
        let w4 = u32x4(words[0], words[1], words[2], words[3]);
        let byte = u32x4_splat(0xff);
        let channels = [
            v128_and(w4, byte),
            v128_and(u32x4_shr(w4, 8), byte),
            v128_and(u32x4_shr(w4, 16), byte),
            u32x4_shr(w4, 24),
        ];
        channels.map(|c| Lane4(f32x4_convert_u32x4(v128_and(c, inb.0))).mul(scale))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let px = words.map(|word| Lane4::from_u8x4(word.to_le_bytes()));
        let quad = Lane4::transpose4(px);
        core::array::from_fn(|c| quad[c].and(inb).mul(scale))
    }
}

/// One sRGB RGBA8 level's four texels at integer `(x, y)`, decoded to linear RGBA and
/// `[0, 0, 0, 0]` outside `0..w x 0..h`.
#[inline(always)]
fn texel_fetch_srgb_u8_quad(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    x: Lane4,
    y: Lane4,
) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let words = gather_u8_words(pixels, idx);
    let px = words.map(|word| srgb_u8_to_lane4(word.to_le_bytes()));
    let quad = Lane4::transpose4(px);
    core::array::from_fn(|c| quad[c].and(inb))
}

#[inline(always)]
fn f32_lane_clamped(pixels: &[[f32; 4]], index: usize, last: usize) -> Lane4 {
    let px = pixels[index.min(last)];
    Lane4::from_f32s(px[0], px[1], px[2], px[3])
}

/// Gathers one quad's four RGBA32F lanes directly into the transpose input.
#[inline(always)]
fn gather_f32_lanes(pixels: &[[f32; 4]], idx: [usize; 4]) -> [Lane4; 4] {
    // Callers pass a non-empty slice; clamping to its last index gives LLVM a local bound proof.
    let last = pixels.len() - 1;
    [
        f32_lane_clamped(pixels, idx[0], last),
        f32_lane_clamped(pixels, idx[1], last),
        f32_lane_clamped(pixels, idx[2], last),
        f32_lane_clamped(pixels, idx[3], last),
    ]
}

/// One RGBA32F level's four texels at integer `(x, y)`, `[0, 0, 0, 0]` when outside.
#[inline(always)]
fn texel_fetch_f32_quad(pixels: &[[f32; 4]], w: usize, h: usize, x: Lane4, y: Lane4) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let quad = Lane4::transpose4(gather_f32_lanes(pixels, idx));
    core::array::from_fn(|c| quad[c].and(inb))
}

/// Zero-LOD RGBA8/sRGB fast path plus the varying-LOD and per-lane fallbacks for
/// [`BoundSamplers::texel_fetch_2d_16`]; outlined so the float fast path stays small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn texel_fetch_2d_16_other(
    tex: &Texture,
    levels: Option<&[MipLevel]>,
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    zero_lod: bool,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    if zero_lod {
        if let Some(level) = levels.and_then(|l| l.first()) {
            if let TexelData::U8(bytes) = &level.data {
                let w = level.width as usize;
                let h = level.height as usize;
                let count = w.saturating_mul(h);
                if count != 0 {
                    if let Some(pixels) = bytes.as_chunks::<4>().0.get(..count) {
                        let srgb = level.is_srgb();
                        for q in 0..4 {
                            if qm & (1 << q) == 0 {
                                continue;
                            }
                            let color = if srgb {
                                texel_fetch_srgb_u8_quad(pixels, w, h, x.0[q], y.0[q])
                            } else {
                                texel_fetch_u8_quad(pixels, w, h, x.0[q], y.0[q])
                            };
                            write_quad_into(out, q, color);
                        }
                        return;
                    }
                }
            }
        }
    }
    if zero_lod {
        texel_fetch_2d_16_fallback(tex, levels, x, y, lod, qm, out);
        return;
    }
    texel_fetch_2d_16_fallback(tex, levels, x, y, lod, qm, out);
}

/// Varying-LOD and per-lane fallbacks for [`BoundSamplers::texel_fetch_2d_16`], outlined so the
/// zero-LOD format fast paths stay small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn texel_fetch_2d_16_fallback(
    tex: &Texture,
    levels: Option<&[MipLevel]>,
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    if let Some(levels) = levels {
        if levels
            .iter()
            .all(|l| matches!(l.data, TexelData::U8(_)) && !l.is_srgb())
            && texel_fetch_2d_16_varying(levels, x, y, lod, qm, out)
        {
            return;
        }
    }
    texel_fetch_2d_lane_16(tex, x, y, lod, qm, out);
}

/// Cold per-lane `texelFetch` fallback for float storage, a missing level, or a varying LOD on
/// a non-U8 level. Outlined so the batched hot path keeps no scalar level walk inline.
#[cold]
#[inline(never)]
fn texel_fetch_2d_lane_16(
    tex: &Texture,
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        write_quad_into(out, q, tex.texel_fetch_2d(x.0[q], y.0[q], lod.0[q]));
    }
}

/// Per-lane level select plus the zero-filled RGBA8 fetch for a varying LOD; false when a
/// selected level is not U8 storage.
#[cold]
#[inline(never)]
fn texel_fetch_2d_16_varying(
    levels: &[MipLevel],
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = levels.len().saturating_sub(1);
    let scale = Lane4::splat_f32(INV_255);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let ls = lod.0[q].to_f32s();
        let xs = x.0[q].to_f32s();
        let ys = y.0[q].to_f32s();
        let mut px = [Lane4::zero(); 4];
        for l in 0..4 {
            let idx = if ls[l].is_finite() {
                (round_nonneg(ls[l]) as usize).min(max)
            } else {
                0
            };
            let Some(level) = levels.get(idx) else {
                return false;
            };
            let TexelData::U8(bytes) = &level.data else {
                return false;
            };
            let (w, h) = (level.width as usize, level.height as usize);
            let ix = xs[l] as i64;
            let iy = ys[l] as i64;
            if ix >= 0 && ix < w as i64 && iy >= 0 && iy < h as i64 {
                px[l] = fetch_u8_lane(bytes.as_chunks::<4>().0, iy as usize * w + ix as usize);
            }
        }
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
    true
}

/// GL ES 2.0 §3.7.5 face selection; returns `(face, s, t)` in face-local coordinates.
fn cube_face(rx: f32, ry: f32, rz: f32) -> (usize, f32, f32) {
    let ax = rx.abs();
    let ay = ry.abs();
    let az = rz.abs();
    let ma = ax.max(ay).max(az);
    if ma == 0.0 || !ma.is_finite() {
        return (0, 0.5, 0.5);
    }
    let (face, sc, tc) = if ax >= ay && ax >= az {
        if rx > 0.0 {
            (0, -rz, -ry)
        } else {
            (1, rz, -ry)
        }
    } else if ay >= az {
        if ry > 0.0 {
            (2, rx, rz)
        } else {
            (3, rx, -rz)
        }
    } else if rz > 0.0 {
        (4, rx, -ry)
    } else {
        (5, -rx, -ry)
    };
    (face, (sc / ma + 1.0) * 0.5, (tc / ma + 1.0) * 0.5)
}

/// `f32::max` lane-wise: a NaN operand yields the other one, as the scalar projection does.
#[inline(always)]
fn max_num(a: Lane4, b: Lane4) -> Lane4 {
    // `Lane4::max` is `pmax` on wasm (`a < b ? b : a`), which returns `a` when `a` is NaN;
    // selecting `b` for a NaN `a` restores scalar `f32::max`.
    let m = a.max(b);
    Lane4::select(a.ne(a), b, m)
}

/// [`cube_face`] for four directions at once: `(face, s, t)` per lane, same bits as scalar.
#[inline(always)]
fn cube_face_quad(x: Lane4, y: Lane4, z: Lane4) -> (Lane4, Lane4, Lane4) {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let half = Lane4::splat_f32(0.5);
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let ma = max_num(max_num(ax, ay), az);
    let x_major = ax.ge(ay).and(ax.ge(az));
    let y_major = x_major.not().and(ay.ge(az));
    let (pos_x, pos_y, pos_z) = (x.gt(zero), y.gt(zero), z.gt(zero));
    // x: `(0, -rz, -ry)`/`(1, rz, -ry)`, y: `(2, rx, rz)`/`(3, rx, -rz)`,
    // z: `(4, rx, -ry)`/`(5, -rx, -ry)`, in the same priority order as the scalar table.
    let s = Lane4::select(
        x_major,
        Lane4::select(pos_x, z.neg(), z),
        Lane4::select(y_major, x, Lane4::select(pos_z, x, x.neg())),
    );
    let t = Lane4::select(
        x_major,
        y.neg(),
        Lane4::select(y_major, Lane4::select(pos_y, z, z.neg()), y.neg()),
    );
    let face = Lane4::select(
        x_major,
        Lane4::select(pos_x, zero, one),
        Lane4::select(
            y_major,
            Lane4::select(pos_y, Lane4::splat_f32(2.0), Lane4::splat_f32(3.0)),
            Lane4::select(pos_z, Lane4::splat_f32(4.0), Lane4::splat_f32(5.0)),
        ),
    );
    // A zero or non-finite major axis selects face 0 at the face centre.
    let bad = ma
        .eq(zero)
        .or(ma.ne(ma))
        .or(ma.eq(Lane4::splat_f32(f32::INFINITY)));
    let s = Lane4::select(bad, half, s.div(ma).add(one).mul(half));
    let t = Lane4::select(bad, half, t.div(ma).add(one).mul(half));
    (Lane4::select(bad, zero, face), s, t)
}

/// Face index from lane 0 of a [`cube_face_quad`] result, which is always `0..=5`.
#[inline(always)]
fn cube_face_index(face: Lane4) -> usize {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i = crate::math::trunc_i32_bounded_v128(face.0);
        i32x4_extract_lane::<0>(i) as usize
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        face.to_f32s()[0] as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rounds a bilinear fraction to the `0..=256` fixed-point weight of the TMU formula.
    fn fixed_weight(f: f32) -> i16 {
        ((f * 256.0 + 0.5) as i32).clamp(0, 256) as i16
    }

    /// Builds the target's weight vector from four fixed-point weights.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn weight4(a: i32, b: i32, c: i32, d: i32) -> Weight4 {
        core::arch::wasm32::i32x4(a, b, c, d)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    fn weight4(a: i32, b: i32, c: i32, d: i32) -> Weight4 {
        [a, b, c, d]
    }

    fn upload_rgba8(width: u32, height: u32, bytes: &[u8]) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            width,
            height,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(bytes),
            UnpackParams::default(),
        )
        .expect("upload");
        tex
    }

    /// Builds a `width x height` RGBA8 texture with `r = x * 64`, `g = y * 64`.
    fn gradient(width: u32, height: u32) -> Texture {
        let mut bytes = Vec::new();
        for y in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(&[(x * 64) as u8, (y * 64) as u8, 0, 255]);
            }
        }
        upload_rgba8(width, height, &bytes)
    }

    fn nearest_state(wrap_s: WrapMode) -> SamplerState {
        SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Nearest,
            wrap_s,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        }
    }

    fn sample(tex: &Texture, state: &SamplerState, u: f32, v: f32) -> [f32; 4] {
        let out = tex.sample_2d_lod(
            state,
            Lane4::splat_f32(u),
            Lane4::splat_f32(v),
            Lane4::zero(),
        );
        [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ]
    }

    /// Two uniform RGBA8 levels, red at level 0 and green at level 1, so the sampled colour
    /// names the selected mip level exactly.
    fn two_level_texture() -> Texture {
        let mut tex = upload_rgba8(8, 8, &[255, 0, 0, 255].repeat(64));
        tex.faces[0].push(MipLevel {
            width: 4,
            height: 4,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8([0, 255, 0, 255].repeat(16)),
        });
        tex
    }

    /// Reads quad 0 of a 16-wide colour back as four f32 channels.
    fn quad0(out: &[Lane16; 4]) -> [f32; 4] {
        let c = quad_color(out, 0);
        [
            c[0].to_f32s()[0],
            c[1].to_f32s()[0],
            c[2].to_f32s()[0],
            c[3].to_f32s()[0],
        ]
    }

    #[test]
    fn coarse_lod_matches_a_2x2_quad_and_the_unbiased_control_is_one_level_high() {
        let tex = two_level_texture();
        let state = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        // 1-pixel spacing: du/dx is one texel over the 8-texel axis, so the LOD is exactly 0.
        let exact_u = Lane4::from_f32s(0.0, 0.125, 0.0, 0.125);
        let exact_v = Lane4::from_f32s(0.0, 0.0, 0.125, 0.125);
        // 2-pixel spacing: the same slope sampled twice as far apart doubles rho.
        let coarse_u = Lane4::from_f32s(0.0, 0.25, 0.0, 0.25);
        let coarse_v = Lane4::from_f32s(0.0, 0.0, 0.25, 0.25);
        assert_eq!(state.implicit_lod(exact_u, exact_v, 8, 8), 0.0);
        assert_eq!(state.implicit_lod(coarse_u, coarse_v, 8, 8), 1.0);
        let mut coarse_state = state;
        coarse_state.lod_bias = SUPER_QUAD_LOD_BIAS;
        assert_eq!(coarse_state.implicit_lod(coarse_u, coarse_v, 8, 8), 0.0);

        let mut exact_bound = BoundSamplers::new();
        assert!(exact_bound.bind(0, &tex, state));
        let mut coarse_bound = BoundSamplers::new();
        assert!(coarse_bound.bind(0, &tex, state));
        coarse_bound.set_coarse_lod(true);
        let active = Lane16::all_ones();
        let lane16 = |u: Lane4, v: Lane4| (Lane16([u; 4]), Lane16([v; 4]));
        let mut exact_out = [Lane16::zero(); 4];
        let mut biased_out = [Lane16::zero(); 4];
        let mut control_out = [Lane16::zero(); 4];
        let (eu, ev) = lane16(exact_u, exact_v);
        exact_bound.sample_2d_16(0, &eu, &ev, &active, &mut exact_out);
        let (cu, cv) = lane16(coarse_u, coarse_v);
        coarse_bound.sample_2d_16(0, &cu, &cv, &active, &mut biased_out);
        // Negative control: the same coarse centres without the -1 bias pick level 1.
        exact_bound.sample_2d_16(0, &cu, &cv, &active, &mut control_out);
        let red = [1.0, 0.0, 0.0, 1.0];
        let green = [0.0, 1.0, 0.0, 1.0];
        assert_eq!(quad0(&exact_out), red);
        assert_eq!(
            quad0(&biased_out),
            red,
            "coarse bias must land on the exact level"
        );
        assert_eq!(
            quad0(&control_out),
            green,
            "without -1 the control is one level high"
        );
    }

    /// A mipmapped cube quad with 2-pixel lane spacing selects the same level as the exact
    /// 2x2 directions once the coarse bias is applied; without it the control is one high.
    #[test]
    fn coarse_cube_lod_matches_a_2x2_quad_and_the_unbiased_control_is_one_level_high() {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            tex.upload_2d(
                face,
                0,
                8,
                8,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[255, 0, 0, 255].repeat(64)),
                UnpackParams::default(),
            )
            .expect("cube upload");
            tex.faces[face].push(MipLevel {
                width: 4,
                height: 4,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8([0, 255, 0, 255].repeat(16)),
            });
        }
        let state = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            ..SamplerState::default()
        };
        // Face +X maps `s = (1 - z) / 2` and `t = (1 - y) / 2`, so these directions move one
        // texel over the 8-texel face at 1-pixel spacing and two at 2-pixel spacing.
        let dirs = |y: [f32; 4], z: [f32; 4]| {
            (
                Lane16([Lane4::splat_f32(1.0); 4]),
                Lane16([Lane4::from_f32s(y[0], y[1], y[2], y[3]); 4]),
                Lane16([Lane4::from_f32s(z[0], z[1], z[2], z[3]); 4]),
            )
        };
        let (ex, ey, ez) = dirs(
            [-0.125, -0.125, 0.125, 0.125],
            [-0.125, 0.125, -0.125, 0.125],
        );
        let (cx, cy, cz) = dirs([-0.25, -0.25, 0.25, 0.25], [-0.25, 0.25, -0.25, 0.25]);
        let active = Lane16::all_ones();
        let mut exact_bound = BoundSamplers::new();
        assert!(exact_bound.bind(0, &tex, state));
        let mut coarse_bound = BoundSamplers::new();
        assert!(coarse_bound.bind(0, &tex, state));
        coarse_bound.set_coarse_lod(true);
        let mut exact_out = [Lane16::zero(); 4];
        let mut biased_out = [Lane16::zero(); 4];
        let mut control_out = [Lane16::zero(); 4];
        exact_bound.sample_cube_16(0, &ex, &ey, &ez, &active, &mut exact_out);
        coarse_bound.sample_cube_16(0, &cx, &cy, &cz, &active, &mut biased_out);
        exact_bound.sample_cube_16(0, &cx, &cy, &cz, &active, &mut control_out);
        let red = [1.0, 0.0, 0.0, 1.0];
        let green = [0.0, 1.0, 0.0, 1.0];
        assert_eq!(quad0(&exact_out), red);
        assert_eq!(
            quad0(&biased_out),
            red,
            "coarse bias must land on the exact level"
        );
        assert_eq!(
            quad0(&control_out),
            green,
            "without -1 the control is one level high"
        );
    }

    #[test]
    fn any_mip_or_dual_filter_flags_mipmaps_and_split_filters() {
        let tex = gradient(4, 4);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, SamplerState::default()));
        assert!(
            !bound.any_mip_or_dual_filter(),
            "equal filters and no mip need no lanes"
        );
        assert!(bound.bind(
            0,
            &tex,
            SamplerState {
                mip_filter: MipFilterMode::Nearest,
                ..SamplerState::default()
            }
        ));
        assert!(
            bound.any_mip_or_dual_filter(),
            "a mip chain reads lane derivatives"
        );
        assert!(bound.bind(
            0,
            &tex,
            SamplerState {
                min_filter: FilterMode::Nearest,
                ..SamplerState::default()
            }
        ));
        assert!(
            bound.any_mip_or_dual_filter(),
            "a split filter pair reads lane derivatives"
        );
    }

    fn red_u8(c: [f32; 4]) -> u32 {
        (c[0] * 255.0).round() as u32
    }

    /// One `sample_2d_shadow_16` result for lane 0 at a splatted coordinate.
    fn shadow_at(bound: &BoundSamplers<'_>, u: f32, v: f32, ref_z: f32) -> f32 {
        bound
            .sample_2d_shadow_16(
                0,
                &Lane16::splat_f32(u),
                &Lane16::splat_f32(v),
                &Lane16::splat_f32(ref_z),
                &Lane16::all_ones(),
            )
            .to_array()[0]
    }

    /// One 8-bit step: the most a fixed-point bilinear tap can differ from the f32 blend.
    const FIXED_STEP: f32 = 1.0 / 255.0;

    /// Compares a U8 fast-path lane with the f32 reference; `tol` is `0.0` where it is exact.
    fn assert_close(got: f32, want: f32, tol: f32, case: &str) {
        assert!(
            (got - want).abs() <= tol,
            "{case}: {got} vs {want} (tolerance {tol})"
        );
    }

    fn assert_texel(actual: [f32; 4], expected: [u8; 4]) {
        for i in 0..4 {
            let want = expected[i] as f32 / 255.0;
            assert!(
                (actual[i] - want).abs() < 1e-3,
                "channel {i}: {} vs {want}",
                actual[i]
            );
        }
    }

    #[test]
    fn sample_2d_16_matches_per_quad_sample_2d_for_pot_npot_and_mipmapped() {
        let u = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 5.0) * 0.23));
        let v = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 2.0) * 0.17));
        let lod = Lane16::from_array(core::array::from_fn(|i| i as f32 * 0.2 - 1.0));
        let active =
            Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(9.0));
        for (w, h) in [(4, 4), (3, 3), (1, 1)] {
            for mip in [
                MipFilterMode::None,
                MipFilterMode::Nearest,
                MipFilterMode::Linear,
            ] {
                let mut tex = gradient(w, h);
                if mip != MipFilterMode::None {
                    tex.generate_mipmaps();
                }
                for wrap in [
                    WrapMode::Repeat,
                    WrapMode::ClampToEdge,
                    WrapMode::MirroredRepeat,
                ] {
                    let state = SamplerState {
                        mip_filter: mip,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    let mut batch = [Lane16::splat_f32(7.0); 4];
                    let mut batch_lod = [Lane16::splat_f32(7.0); 4];
                    bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                    bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
                    for q in 0..4 {
                        let expected = if active.0[q].any_true() {
                            bound.sample_2d(0, u.0[q], v.0[q])
                        } else {
                            [Lane4::zero(); 4]
                        };
                        let expected_lod = if active.0[q].any_true() {
                            bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q])
                        } else {
                            [Lane4::zero(); 4]
                        };
                        for c in 0..4 {
                            assert_eq!(
                                batch[c].0[q].to_bits(),
                                expected[c].to_bits(),
                                "{w} {h} {mip:?} {wrap:?} q{q} c{c} u={:?} v={:?}",
                                u.0[q].to_f32s(),
                                v.0[q].to_f32s()
                            );
                            assert_eq!(batch_lod[c].0[q].to_bits(), expected_lod[c].to_bits());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn mipmapped_batches_match_quad_sampling_for_lod_and_edge_cases() {
        let mut tex = gradient(8, 8);
        tex.generate_mipmaps();
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::from_f32s(1.0, 0.0, 0.0, 0.0).ne(Lane4::zero()),
            Lane4::zero(),
            Lane4::all_ones(),
        ]);
        for mip in [MipFilterMode::Nearest, MipFilterMode::Linear] {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(
                0,
                &tex,
                SamplerState {
                    mip_filter: mip,
                    ..SamplerState::default()
                }
            ));
            for scale in [0.01, 0.25, 0.36, 0.8, -1.0] {
                let u = Lane16::from_array(core::array::from_fn(|i| {
                    let s = if scale < 0.0 {
                        [0.01, 0.25, 0.36, 0.8][i / 4]
                    } else {
                        scale
                    };
                    (i % 4) as f32 * s
                }));
                let v = Lane16::from_array(core::array::from_fn(|i| (i / 4) as f32 * 0.13));
                for values in [
                    [0.0; 16],
                    [1.2; 16],
                    [1.5; 16],
                    core::array::from_fn(|i| (i / 4) as f32 * 0.8),
                    core::array::from_fn(|i| if i % 4 == 0 { f32::NAN } else { 1.2 }),
                ] {
                    let lod = Lane16::from_array(values);
                    let mut batch = [Lane16::zero(); 4];
                    let mut batch_lod = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                    bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
                    for q in 0..4 {
                        let (expected, expected_lod) = if active.0[q].any_true() {
                            (
                                bound.sample_2d(0, u.0[q], v.0[q]),
                                bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                            )
                        } else {
                            ([Lane4::zero(); 4], [Lane4::zero(); 4])
                        };
                        for c in 0..4 {
                            assert_eq!(
                                batch[c].0[q].to_bits(),
                                expected[c].to_bits(),
                                "{mip:?} {scale} q={q} c={c}"
                            );
                            assert_eq!(
                                batch_lod[c].0[q].to_bits(),
                                expected_lod[c].to_bits(),
                                "{mip:?} {scale} q={q} c={c} lod={values:?}"
                            );
                        }
                    }
                }
            }
            let u = Lane16::from_array(core::array::from_fn(|i| match i % 4 {
                0 => f32::INFINITY,
                1 => f32::NAN,
                _ => 0.25,
            }));
            let v = Lane16::splat_f32(0.25);
            let lod = Lane16::splat_f32(0.0);
            let mut batch = [Lane16::zero(); 4];
            let mut batch_lod = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &active, &mut batch);
            bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
            for q in 0..4 {
                let expected = if active.0[q].any_true() {
                    bound.sample_2d(0, u.0[q], v.0[q])
                } else {
                    [Lane4::zero(); 4]
                };
                let expected_lod = if active.0[q].any_true() {
                    bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q])
                } else {
                    [Lane4::zero(); 4]
                };
                for c in 0..4 {
                    assert_eq!(batch[c].0[q].to_bits(), expected[c].to_bits());
                    assert_eq!(batch_lod[c].0[q].to_bits(), expected_lod[c].to_bits());
                }
            }
        }
    }

    #[test]
    fn trilinear_batch_matches_independently_uploaded_mip_levels() {
        let active = Lane16::all_ones();
        let u = Lane16::from_array(core::array::from_fn(|i| {
            (i % 4) as f32 * [0.01, 0.09, 0.18, 0.8][i / 4]
        }));
        let v = Lane16::from_array(core::array::from_fn(|i| (i / 4) as f32 * 0.13));
        for replacement in [
            MipLevel {
                width: 3,
                height: 2,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8((0..24).map(|i| i * 10).collect()),
            },
            MipLevel {
                width: 4,
                height: 4,
                depth: 1,
                format: TexFormat::Rgba32F,
                data: TexelData::F32(vec![0.25; 64]),
            },
            MipLevel {
                width: 4,
                height: 4,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8(vec![128; 12]),
            },
            MipLevel {
                width: 0,
                height: 0,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8(vec![]),
            },
        ] {
            let mut tex = gradient(8, 8);
            tex.generate_mipmaps();
            tex.faces[0][1] = replacement;
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                let state = SamplerState {
                    mip_filter: MipFilterMode::Linear,
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                for q in 0..4 {
                    let expected = if active.0[q].any_true() {
                        bound.sample_2d(0, u.0[q], v.0[q])
                    } else {
                        [Lane4::zero(); 4]
                    };
                    for c in 0..4 {
                        assert_eq!(
                            batch[c].0[q].to_bits(),
                            expected[c].to_bits(),
                            "{wrap:?} q={q} c={c}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn sample_cube_16_matches_per_quad_sample_cube() {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            tex.upload_2d(
                face,
                0,
                2,
                2,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[face as u8 * 30; 16]),
                UnpackParams::default(),
            )
            .expect("cube upload");
        }
        tex.generate_mipmaps();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(
            0,
            &tex,
            SamplerState {
                mip_filter: MipFilterMode::Linear,
                ..SamplerState::default()
            }
        ));
        let x = Lane16::from_array(core::array::from_fn(|i| {
            if i < 4 {
                1.0
            } else {
                (i as f32 - 7.5) * 0.3
            }
        }));
        let y = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 5.0) * 0.2));
        let z = Lane16::splat_f32(0.7);
        let active =
            Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(10.0));
        let mut batch = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &x, &y, &z, &active, &mut batch);
        for q in 0..4 {
            let expected = if active.0[q].any_true() {
                bound.sample_cube(0, x.0[q], y.0[q], z.0[q])
            } else {
                [Lane4::zero(); 4]
            };
            for c in 0..4 {
                assert_eq!(batch[c].0[q].to_bits(), expected[c].to_bits());
            }
        }
    }

    /// 16-wide POT cube sampling matches the 4-wide path for same-face and cross-face quads.
    #[test]
    fn sample_cube_16_pot_same_and_cross_face_matches_per_quad() {
        let non_mip = textured_cube(8);
        let mip = mipmapped_cube(8);
        let mut quads = Vec::new();
        for face in [0usize, 2, 4] {
            quads.push(face_quad(face, -0.3, -0.2, 0.4, 0.4));
        }
        quads.push(([1.0, 0.2, 1.0, 0.3], [0.2, 1.0, 0.3, 1.0], [0.1; 4]));
        let xs = Lane16::from_array(core::array::from_fn(|i| quads[i / 4].0[i % 4]));
        let ys = Lane16::from_array(core::array::from_fn(|i| quads[i / 4].1[i % 4]));
        let zs = Lane16::from_array(core::array::from_fn(|i| quads[i / 4].2[i % 4]));
        let active = Lane16::all_ones();
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::None,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
        ];
        for tex in [&non_mip, &mip] {
            for state in states {
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, tex, state));
                let mut batch = [Lane16::zero(); 4];
                bound.sample_cube_16(0, &xs, &ys, &zs, &active, &mut batch);
                for q in 0..4 {
                    let expected = bound.sample_cube(0, xs.0[q], ys.0[q], zs.0[q]);
                    for c in 0..4 {
                        assert_eq!(
                            batch[c].0[q].to_bits(),
                            expected[c].to_bits(),
                            "{state:?} q{q} c{c}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn batch_sampling_preserves_empty_and_short_texture_behavior() {
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::zero(),
            Lane4::from_f32s(1.0, 0.0, 0.0, 0.0).ne(Lane4::zero()),
            Lane4::all_ones(),
        ]);
        let u = Lane16::from_array(core::array::from_fn(|i| match i {
            0 => f32::INFINITY,
            1 => f32::NEG_INFINITY,
            2 => f32::NAN,
            3 => f32::MAX,
            _ => i as f32 * 0.13,
        }));
        let v = Lane16::splat_f32(0.25);
        let empty = Texture::new(TextureTarget::Tex2D);
        let mut short = gradient(4, 4);
        short.faces[0][0].data = TexelData::U8(vec![128; 12]);
        let mut float = gradient(4, 4);
        float.faces[0][0].data = TexelData::F32(vec![0.5; 64]);
        let pot = gradient(4, 4);
        let npot = gradient(3, 3);
        for (name, tex) in [
            ("empty", &empty),
            ("short", &short),
            ("float", &float),
            ("pot", &pot),
            ("npot", &npot),
        ] {
            for state in [
                SamplerState::default(),
                SamplerState {
                    min_filter: FilterMode::Nearest,
                    ..SamplerState::default()
                },
                SamplerState {
                    wrap_s: WrapMode::ClampToEdge,
                    ..SamplerState::default()
                },
                SamplerState {
                    wrap_s: WrapMode::MirroredRepeat,
                    ..SamplerState::default()
                },
            ] {
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, tex, state));
                for slot in [0, 1] {
                    let mut batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(slot, &u, &v, &active, &mut batch);
                    for q in 0..4 {
                        let expected = if active.0[q].any_true() {
                            bound.sample_2d(slot, u.0[q], v.0[q])
                        } else {
                            [Lane4::zero(); 4]
                        };
                        for c in 0..4 {
                            assert_eq!(
                                batch[c].0[q].to_bits(),
                                expected[c].to_bits(),
                                "{name} {state:?} slot {slot} q{q} c{c}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wrap_modes_repeat_clamp_mirror() {
        let tex = gradient(4, 4);
        let repeat = nearest_state(WrapMode::Repeat);
        assert_eq!(red_u8(sample(&tex, &repeat, 1.25, 0.1)), 64);
        assert_eq!(red_u8(sample(&tex, &repeat, -0.25, 0.1)), 192);

        let clamp = nearest_state(WrapMode::ClampToEdge);
        assert_eq!(red_u8(sample(&tex, &clamp, 1.25, 0.1)), 192);
        assert_eq!(red_u8(sample(&tex, &clamp, -0.25, 0.1)), 0);

        let mirror = nearest_state(WrapMode::MirroredRepeat);
        assert_eq!(red_u8(sample(&tex, &mirror, 1.25, 0.1)), 128);
        assert_eq!(red_u8(sample(&tex, &mirror, -0.25, 0.1)), 0);

        let npot = gradient(3, 3);
        assert_eq!(red_u8(sample(&npot, &repeat, 1.5, 0.1)), 64);
        assert_eq!(red_u8(sample(&npot, &repeat, -0.25, 0.1)), 128);
    }

    #[test]
    fn gl_enum_decoding() {
        assert_eq!(WrapMode::from_gl(0x2901), Some(WrapMode::Repeat));
        assert_eq!(WrapMode::from_gl(0x812F), Some(WrapMode::ClampToEdge));
        assert_eq!(WrapMode::from_gl(0x8370), Some(WrapMode::MirroredRepeat));
        assert_eq!(WrapMode::from_gl(0x1234), None);
        assert_eq!(TexFormat::from_gl(0x881A), Some(TexFormat::Rgba16F));
        assert_eq!(TexFormat::from_gl(0x8229), Some(TexFormat::R8));
        assert_eq!(
            TexDataType::from_gl(0x8363),
            Some(TexDataType::UnsignedShort565)
        );
        assert_eq!(TexFormat::Rgba8.channels(), 4);
        assert_eq!(TexFormat::LuminanceAlpha8.channels(), 2);
        assert!(TexFormat::Rgba32F.is_float());
        assert!(!TexFormat::Rgb8.is_float());

        let mut state = SamplerState::default();
        assert_eq!(state.min_filter, FilterMode::Linear);
        assert_eq!(state.mip_filter, MipFilterMode::None);
        assert_eq!(state.wrap_s, WrapMode::Repeat);
        assert!(state.set_min_gl(0x2703));
        assert_eq!(state.min_filter, FilterMode::Linear);
        assert_eq!(state.mip_filter, MipFilterMode::Linear);
        assert!(state.set_mag_gl(0x2600));
        assert_eq!(state.mag_filter, FilterMode::Nearest);
        assert!(state.set_wrap_s_gl(0x812F));
        assert_eq!(state.wrap_s, WrapMode::ClampToEdge);
        assert!(state.set_wrap_t_gl(0x8370));
        assert_eq!(state.wrap_t, WrapMode::MirroredRepeat);
        assert!(!state.set_min_gl(0));
    }

    #[test]
    fn upload_alpha8_rgb8_rgba8() {
        let mut alpha = Texture::new(TextureTarget::Tex2D);
        alpha
            .upload_2d(
                0,
                0,
                2,
                1,
                TexFormat::Alpha8,
                TexDataType::UnsignedByte,
                Some(&[255, 128]),
                UnpackParams::default(),
            )
            .expect("alpha8");
        let (w, h, data) = alpha.copy_rgba8(0, 0).expect("level 0");
        assert_eq!((w, h), (2, 1));
        assert_eq!(data, vec![0, 0, 0, 255, 0, 0, 0, 128]);

        let rgba = upload_rgba8(1, 1, &[10, 20, 30, 40]);
        assert_eq!(
            rgba.copy_rgba8(0, 0).expect("level 0").2,
            vec![10, 20, 30, 40]
        );

        let mut rgb = Texture::new(TextureTarget::Tex2D);
        rgb.upload_2d(
            0,
            0,
            1,
            1,
            TexFormat::Rgb8,
            TexDataType::UnsignedByte,
            Some(&[1, 2, 3]),
            UnpackParams::default(),
        )
        .expect("rgb8");
        assert_eq!(rgb.copy_rgba8(0, 0).expect("level 0").2, vec![1, 2, 3, 255]);
    }

    #[test]
    fn upload_rgba16f_half_float() {
        let half_bits: [u16; 4] = [0x3C00, 0x0000, 0x3800, 0x4000];
        let mut bytes = Vec::new();
        for bits in half_bits {
            bytes.extend_from_slice(&bits.to_le_bytes());
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            1,
            1,
            TexFormat::Rgba16F,
            TexDataType::HalfFloat,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("rgba16f");
        assert!(tex.is_float);
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0x4000), 2.0);
        assert_eq!(
            tex.copy_rgba8(0, 0).expect("level 0").2,
            vec![255, 0, 128, 255]
        );
    }

    #[test]
    fn f16_conversion_roundtrips_every_non_nan_bit_pattern() {
        for bits in 0u16..=u16::MAX {
            let f = f16_to_f32(bits);
            let back = f32_to_f16(f);
            let exp = (bits >> 10) & 0x1f;
            let mant = bits & 0x03ff;
            if exp == 0x1f && mant != 0 {
                assert!(f16_to_f32(back).is_nan(), "NaN {bits:#06x} -> {back:#06x}");
            } else {
                assert_eq!(back, bits, "half {bits:#06x} -> {f:?} -> {back:#06x}");
            }
        }
        assert_eq!(f32_to_f16(0.0), 0x0000);
        assert_eq!(f32_to_f16(-0.0), 0x8000);
        assert_eq!(f32_to_f16(f32::INFINITY), 0x7c00);
        assert_eq!(f32_to_f16(f32::NEG_INFINITY), 0xfc00);
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        assert_eq!(
            f32_to_f16(1.0 + 2.0f32.powi(-11)),
            0x3c00,
            "tie to even mantissa"
        );
        assert_eq!(
            f32_to_f16(1.0 + 3.0 * 2.0f32.powi(-11)),
            0x3c02,
            "odd tie rounds up"
        );
        assert_eq!(f32_to_f16(65519.0), 0x7bff);
        assert_eq!(
            f32_to_f16(65520.0),
            0x7c00,
            "overflow tie rounds to infinity"
        );
        assert_eq!(f32_to_f16(2.0f32.powi(-24)), 0x0001, "min subnormal");
        assert_eq!(
            f32_to_f16(2.0f32.powi(-25)),
            0x0000,
            "half min subnormal ties to zero"
        );
    }

    #[test]
    fn f16_to_f32_x4_matches_scalar_for_every_half_bit_pattern() {
        for base in (0..=0xffffu32).step_by(4) {
            let h = [
                base as u16,
                (base + 1) as u16,
                (base + 2) as u16,
                (base + 3) as u16,
            ];
            let got = f16_to_f32_x4(h).to_bits();
            for i in 0..4 {
                let want = f16_to_f32(h[i]);
                assert_eq!(got[i], want.to_bits(), "half {:#06x}", h[i]);
            }
        }
    }

    #[test]
    fn f32_to_f16_x4_matches_scalar_across_edge_and_half_values() {
        let mut values = vec![
            0.0f32,
            -0.0,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::from_bits(0x007f_ffff),
            2.0f32.powi(-24),
            -2.0f32.powi(-24),
            2.0f32.powi(-25),
            2.0f32.powi(-26),
            2.0f32.powi(-14),
            2.0f32.powi(-15),
            0.5,
            1.0,
            1.5,
            -1.0,
            -1.5,
            65504.0,
            65519.0,
            65520.0,
            65536.0,
            f32::MAX,
            f32::MIN,
            -65504.0,
            -65520.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -f32::NAN,
            f32::from_bits(0x7fc0_0001),
            f32::from_bits(0xffc0_0001),
            1.0 + 2.0f32.powi(-11),
            1.0 + 3.0 * 2.0f32.powi(-11),
            1.0 - 2.0f32.powi(-11),
            1.0 - 2.0f32.powi(-12),
        ];
        for bits in 0..=0xffffu32 {
            values.push(f16_to_f32(bits as u16));
        }
        let mut state = 0x1234_5678u32;
        for _ in 0..4096 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            values.push(f32::from_bits(state));
        }
        for chunk in values.chunks(4) {
            let mut v = [0.0f32; 4];
            v[..chunk.len()].copy_from_slice(chunk);
            let got = f32_to_f16_x4(v);
            for (i, &value) in chunk.iter().enumerate() {
                assert_eq!(
                    got[i],
                    f32_to_f16(value),
                    "f32 bits {:#010x}",
                    value.to_bits()
                );
            }
        }
    }

    #[test]
    fn f32_to_f16_x4_and_encode_flipped_match_scalar_at_every_boundary() {
        let mut values: Vec<f32> = Vec::new();
        let mut push = |bits: u32| {
            values.push(f32::from_bits(bits));
            values.push(f32::from_bits(bits | 0x8000_0000));
        };
        for bits in 0x387f_f000u32..=0x3880_1000 {
            push(bits);
        }
        for bits in 0x477f_e000u32..=0x4780_1000 {
            push(bits);
        }
        for bits in 0x32ff_f000u32..=0x3300_1000 {
            push(bits);
        }
        drop(push);
        for h in 0u16..=u16::MAX {
            let bits = f16_to_f32(h).to_bits();
            values.push(f32::from_bits(bits));
            values.push(f32::from_bits(bits ^ 0x8000_0000));
        }
        for exp in [113u32, 127, 142] {
            for base in [0u32, 0x7fe000] {
                for low in 0..0x2000u32 {
                    let bits = (exp << 23) | base | low;
                    values.push(f32::from_bits(bits));
                    values.push(f32::from_bits(bits | 0x8000_0000));
                }
            }
        }
        for chunk in values.chunks(4) {
            let mut v = [0.0f32; 4];
            v[..chunk.len()].copy_from_slice(chunk);
            let got = f32_to_f16_x4(v);
            for (i, &value) in chunk.iter().enumerate() {
                assert_eq!(
                    got[i],
                    f32_to_f16(value),
                    "f32 bits {:#010x}",
                    value.to_bits()
                );
            }
        }
        assert_eq!(f32_to_f16(f32::from_bits(0x477f_efff)), 0x7bff);
        assert_eq!(f32_to_f16(f32::from_bits(0x477f_f000)), 0x7c00);
        assert_eq!(f32_to_f16(f32::from_bits(0x3880_0000)), 0x0400);
        assert_eq!(f32_to_f16(-0.0), 0x8000);

        let (mut fast_values, mut slow_values) = (Vec::new(), Vec::new());
        for &value in &values {
            let abs = value.to_bits() & 0x7fff_ffff;
            let fast = abs == 0 || (0x3880_0000..0x477f_f000).contains(&abs);
            if fast {
                fast_values.push(value);
            } else {
                slow_values.push(value);
            }
        }
        let check_encode = |w: usize, source: &[f32]| {
            let row_floats = w * 4;
            let rows = source.len().div_ceil(row_floats).max(1);
            let count = rows * row_floats;
            let rgba: Vec<f32> = (0..count)
                .map(|i| source.get(i).copied().unwrap_or(0.0))
                .collect();
            let mut dst = vec![0x1234u16; count];
            encode_f16_flipped(&mut dst, &rgba, w, rows);
            for row in 0..rows {
                for col in 0..row_floats {
                    let src = (rows - 1 - row) * row_floats + col;
                    let out = row * row_floats + col;
                    assert_eq!(
                        dst[out],
                        f32_to_f16(rgba[src]),
                        "w={w} rows={rows} row={row} col={col} bits={:#010x}",
                        rgba[src].to_bits()
                    );
                }
            }
        };
        check_encode(16, &fast_values);
        check_encode(7, &fast_values);
        check_encode(16, &slow_values);
        check_encode(7, &values);

        let special = [
            0.0f32,
            -0.0,
            1.0,
            -1.0,
            0.5,
            2.0f32.powi(-14),
            2.0f32.powi(-15),
            2.0f32.powi(-24),
            2.0f32.powi(-25),
            f32::from_bits(0x007f_ffff),
            f32::from_bits(0x0080_0000),
            65504.0,
            65519.0,
            65520.0,
            65536.0,
            f32::MAX,
            f32::MIN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -f32::NAN,
            f32::from_bits(0x7fc0_0001),
            f32::from_bits(0xffc0_0001),
            1.0 + 2.0f32.powi(-11),
            1.0 + 3.0 * 2.0f32.powi(-11),
        ];
        let fast = [
            0.0f32,
            -0.0,
            0.25,
            -0.5,
            1.0,
            1.5,
            2.0f32.powi(-14),
            -2.0f32.powi(-14),
            65504.0,
            -65504.0,
            1.0 + 2.0f32.powi(-11),
            1.0 + 3.0 * 2.0f32.powi(-11),
        ];
        let cases: [(usize, usize, &[f32]); 7] = [
            (1, 2, &special),
            (2, 3, &fast),
            (3, 2, &special),
            (5, 3, &special),
            (7, 3, &fast),
            (8, 2, &fast),
            (9, 2, &special),
        ];
        for (w, h, source) in cases {
            let count = w * h * 4;
            let rgba: Vec<f32> = (0..count).map(|i| source[i % source.len()]).collect();
            let mut dst = vec![0x1234u16; count];
            encode_f16_flipped(&mut dst, &rgba, w, h);
            for row in 0..h {
                for col in 0..w * 4 {
                    let src = (h - 1 - row) * w * 4 + col;
                    let out = row * w * 4 + col;
                    assert_eq!(
                        dst[out],
                        f32_to_f16(rgba[src]),
                        "w={w} h={h} row={row} col={col} bits={:#010x}",
                        rgba[src].to_bits()
                    );
                }
            }
        }
        let zero_mix = [
            0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, -0.0, -0.0, -0.0, -0.0, 0.0, 0.0, 0.0, 0.0,
            0.5, 0.0, 0.0, 0.0,
        ];
        let (w, h) = (10usize, 3usize);
        let count = w * h * 4;
        let rgba: Vec<f32> = (0..count).map(|i| zero_mix[i % zero_mix.len()]).collect();
        let mut dst = vec![0x5555u16; count];
        encode_f16_flipped(&mut dst, &rgba, w, h);
        for row in 0..h {
            for col in 0..w * 4 {
                let src = (h - 1 - row) * w * 4 + col;
                let out = row * w * 4 + col;
                assert_eq!(
                    dst[out],
                    f32_to_f16(rgba[src]),
                    "zero mix row {row} col {col}"
                );
            }
        }
    }

    #[test]
    fn rgba16f_levels_store_half_floats_at_eight_bytes_per_texel() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.allocate_storage_fmt(1, 2048, 1024, TexFormat::Rgba16F)
            .expect("storage");
        assert_eq!(tex.level_bytes(0, 0), 16 * 1024 * 1024);
        assert!(matches!(tex.faces[0][0].data, TexelData::F16(_)));
        let bytes = 16 * 1024 * 1024;
        assert_eq!(
            Texture::estimate_storage_level_bytes(2048, 1024, 1, TexFormat::Rgba16F),
            bytes
        );
        assert_eq!(
            Texture::estimate_stored_bytes(
                2048,
                1024,
                1,
                TexFormat::Rgba16F,
                0x1908,
                TexDataType::HalfFloat
            ),
            bytes
        );
        assert_eq!(
            Texture::estimate_stored_bytes(
                2048,
                1024,
                1,
                TexFormat::Rgba16F,
                0x1908,
                TexDataType::Float
            ),
            bytes
        );
        assert_eq!(
            Texture::storage_bytes_per_texel(TexFormat::Rgba16F, 0x1908, TexDataType::HalfFloat),
            8
        );
        // Negative control: full-float storage stays 16 B/texel.
        assert_eq!(
            Texture::estimate_storage_level_bytes(2048, 1024, 1, TexFormat::Rgba32F),
            2 * bytes
        );
    }

    #[test]
    fn rgba16f_uploads_preserve_half_bits_and_encode_general_sources() {
        let pixels = [
            [0x3c00u16, 0xbc00, 0x0001, 0x7bff],
            [0x8000, 0x7c00, 0x3c00, 0x4000],
            [0x0000, 0x0001, 0x7bff, 0xfc00],
        ];
        let bits: Vec<u16> = pixels.iter().flatten().copied().collect();
        let bytes: Vec<u8> = bits.iter().flat_map(|b| b.to_le_bytes()).collect();
        let mut direct = Texture::new(TextureTarget::Tex2D);
        direct
            .upload_2d_src(
                0,
                0,
                3,
                1,
                TexFormat::Rgba16F,
                0x1908,
                TexDataType::HalfFloat,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("half upload");
        assert_eq!(direct.level_bytes(0, 0), 3 * 8);
        let TexelData::F16(stored) = &direct.faces[0][0].data else {
            panic!("expected F16 storage");
        };
        assert_eq!(stored.as_slice(), bits.as_slice());

        let mut floats = Vec::new();
        for v in [0.5f32, -2.0, 0.0, 1.5] {
            floats.extend_from_slice(&v.to_le_bytes());
        }
        let mut general = Texture::new(TextureTarget::Tex2D);
        general
            .upload_2d_src(
                0,
                0,
                1,
                1,
                TexFormat::Rgba16F,
                0x1908,
                TexDataType::Float,
                Some(&floats),
                UnpackParams::default(),
            )
            .expect("float upload");
        let TexelData::F16(stored) = &general.faces[0][0].data else {
            panic!("expected F16 storage");
        };
        let want = [0.5f32, -2.0, 0.0, 1.5].map(f32_to_f16);
        assert_eq!(stored.as_slice(), &want);

        let rows = [
            255u8, 0, 0, 128, 0, 255, 0, 255, 0, 0, 255, 64, 255, 255, 255, 255,
        ];
        let unpack = UnpackParams {
            flip_y: true,
            premultiply_alpha: true,
            ..UnpackParams::default()
        };
        let mut transformed = Texture::new(TextureTarget::Tex2D);
        transformed
            .upload_2d_src(
                0,
                0,
                2,
                2,
                TexFormat::Rgba16F,
                0x1908,
                TexDataType::UnsignedByte,
                Some(&rows),
                unpack,
            )
            .expect("transformed upload");
        let TexelData::F16(stored) = &transformed.faces[0][0].data else {
            panic!("expected F16 storage");
        };
        let premul = |px: [u8; 4]| {
            let a = from_u8(px[3]);
            [
                f32_to_f16(from_u8(px[0]) * a),
                f32_to_f16(from_u8(px[1]) * a),
                f32_to_f16(from_u8(px[2]) * a),
                f32_to_f16(a),
            ]
        };
        assert_eq!(&stored[0..4], &premul([0, 0, 255, 64]));
        assert_eq!(&stored[4..8], &premul([255, 255, 255, 255]));
        assert_eq!(&stored[8..12], &premul([255, 0, 0, 128]));
        assert_eq!(&stored[12..16], &premul([0, 255, 0, 255]));

        let mut rgb = Texture::new(TextureTarget::Tex2D);
        rgb.upload_2d_src(
            0,
            0,
            1,
            1,
            TexFormat::Rgba16F,
            0x1907,
            TexDataType::UnsignedByte,
            Some(&[0, 128, 255]),
            UnpackParams::default(),
        )
        .expect("rgb upload");
        let TexelData::F16(stored) = &rgb.faces[0][0].data else {
            panic!("expected F16 storage");
        };
        let want = [
            f32_to_f16(0.0),
            f32_to_f16(from_u8(128)),
            f32_to_f16(1.0),
            f32_to_f16(1.0),
        ];
        assert_eq!(stored.as_slice(), &want);
    }

    #[test]
    fn rgba16f_subimage_mipmaps_sample_and_fetch() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.allocate_storage_fmt(1, 2, 2, TexFormat::Rgba16F)
            .expect("storage");
        let reds = [0x0000u16, 0x3c00, 0x4000, 0x4400];
        let mut bytes = Vec::new();
        for r in reds {
            for c in [r, 0, 0, 0x3c00] {
                bytes.extend_from_slice(&c.to_le_bytes());
            }
        }
        tex.sub_image_2d_src(
            0,
            0,
            0,
            0,
            2,
            2,
            0x1908,
            TexDataType::HalfFloat,
            &bytes,
            UnpackParams::default(),
        )
        .expect("sub upload");
        assert_eq!(tex.level_bytes(0, 0), 2 * 2 * 8);
        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        assert_eq!(sample_2d_at(&tex, &linear, 0.5, 0.5), [1.75, 0.0, 0.0, 1.0]);
        let fetch = tex.texel_fetch_2d(Lane4::splat_f32(1.0), Lane4::splat_f32(0.0), Lane4::zero());
        assert_eq!(lane0(fetch), [1.0, 0.0, 0.0, 1.0]);

        let mut mips = Texture::new(TextureTarget::Tex2D);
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
                    bytes.extend_from_slice(&f32_to_f16(c).to_le_bytes());
                }
            }
        }
        mips.upload_2d_src(
            0,
            0,
            4,
            4,
            TexFormat::Rgba16F,
            0x1908,
            TexDataType::HalfFloat,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("mip upload");
        mips.generate_mipmaps();
        assert_eq!(mips.mip_count(), 3);
        assert_eq!(mips.level_bytes(0, 0), 16 * 8);
        assert_eq!(mips.level_bytes(0, 1), 4 * 8);
        assert_eq!(mips.level_bytes(0, 2), 8);
        assert!(matches!(mips.faces[0][1].data, TexelData::F16(_)));
        assert!(matches!(mips.faces[0][2].data, TexelData::F16(_)));
        assert_eq!(
            read_level_texel(&mips.faces[0][1], 0),
            [1.75, 0.0, 0.0, 1.0]
        );
        assert_eq!(
            read_level_texel(&mips.faces[0][2], 0),
            [1.75, 0.0, 0.0, 1.0]
        );
    }

    #[test]
    fn upload_unsigned_short_565() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            1,
            1,
            TexFormat::Rgb8,
            TexDataType::UnsignedShort565,
            Some(&[0x00, 0xF8]),
            UnpackParams::default(),
        )
        .expect("565");
        assert_eq!(
            tex.copy_rgba8(0, 0).expect("level 0").2,
            vec![255, 0, 0, 255]
        );
    }

    #[test]
    fn upload_alignment_stride() {
        let padded: [u8; 24] = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0, 10, 11, 12, 13, 14, 15, 16, 17, 18, 0, 0, 0,
        ];
        let mut wide = Texture::new(TextureTarget::Tex2D);
        wide.upload_2d(
            0,
            0,
            3,
            2,
            TexFormat::Rgb8,
            TexDataType::UnsignedByte,
            Some(&padded),
            UnpackParams {
                alignment: 4,
                ..UnpackParams::default()
            },
        )
        .expect("aligned");

        let tight: [u8; 18] = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
        ];
        let mut packed = Texture::new(TextureTarget::Tex2D);
        packed
            .upload_2d(
                0,
                0,
                3,
                2,
                TexFormat::Rgb8,
                TexDataType::UnsignedByte,
                Some(&tight),
                UnpackParams {
                    alignment: 1,
                    ..UnpackParams::default()
                },
            )
            .expect("packed");

        let (_, _, a) = wide.copy_rgba8(0, 0).expect("level 0");
        let (_, _, b) = packed.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(a, b);
        assert_eq!(&a[12..16], &[10, 11, 12, 255]);
    }

    #[test]
    fn upload_flip_y_and_premultiply() {
        let rows: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
        ];
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&rows),
            UnpackParams {
                flip_y: true,
                ..UnpackParams::default()
            },
        )
        .expect("flip");
        let (_, _, flipped) = tex.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(&flipped[0..4], &[0, 0, 255, 255]);
        assert_eq!(&flipped[4..8], &[255, 255, 0, 255]);
        assert_eq!(&flipped[12..16], &[0, 255, 0, 255]);

        let mut pre = Texture::new(TextureTarget::Tex2D);
        pre.upload_2d(
            0,
            0,
            1,
            1,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[128, 64, 32, 128]),
            UnpackParams {
                premultiply_alpha: true,
                ..UnpackParams::default()
            },
        )
        .expect("premultiply");
        let (_, _, premul) = pre.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(premul, vec![64, 32, 16, 128]);
    }

    #[test]
    fn upload_truncated_buffer_pads_zero() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            4,
            4,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[1, 2, 3, 4]),
            UnpackParams::default(),
        )
        .expect("truncated");
        let (w, h, data) = tex.copy_rgba8(0, 0).expect("level 0");
        assert_eq!((w, h), (4, 4));
        assert_eq!(data.len(), 64);
        assert_eq!(&data[0..4], &[1, 2, 3, 4]);
        assert!(data[4..].iter().all(|b| *b == 0));
    }

    #[test]
    fn sub_image_partial_update() {
        let mut tex = upload_rgba8(4, 4, &[0u8; 64]);
        let red = [255u8, 0, 0, 255];
        let patch = [red, red, red, red].concat();
        tex.sub_image_2d(
            0,
            0,
            1,
            1,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            &patch,
            UnpackParams::default(),
        )
        .expect("sub image");
        let (_, _, data) = tex.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(&data[20..24], &red);
        assert_eq!(&data[24..28], &red);
        assert_eq!(&data[0..4], &[0, 0, 0, 0]);
        assert_eq!(&data[60..64], &[0, 0, 0, 0]);
    }

    fn solid_level(tex: &mut Texture, level: usize, width: u32, height: u32, color: [u8; 4]) {
        let bytes = color.repeat((width * height) as usize);
        tex.upload_2d(
            0,
            level,
            width,
            height,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("level upload");
    }

    #[test]
    fn generate_mipmaps_box_filter() {
        let mut texels = Vec::new();
        for y in 0..4 {
            for x in 0..4 {
                let white = (x + y) % 2 == 0;
                texels.extend_from_slice(if white {
                    &[255, 255, 255, 255]
                } else {
                    &[0, 0, 0, 255]
                });
            }
        }
        let mut tex = upload_rgba8(4, 4, &texels);
        tex.generate_mipmaps();
        assert_eq!(tex.mip_count(), 3);
        assert_eq!(tex.size_at_lod(1), (2.0, 2.0));
        assert_eq!(tex.size_at_lod(2), (1.0, 1.0));
        assert_eq!(
            tex.copy_rgba8(0, 2).expect("mip 2").2,
            vec![128, 128, 128, 255]
        );
        assert_eq!(
            tex.copy_rgba8(0, 1).expect("mip 1").2,
            [128u8, 128, 128, 255].repeat(4)
        );
    }

    #[test]
    fn level_dims_reports_the_stored_face_level() {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        tex.upload_2d(
            2,
            1,
            3,
            5,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            None,
            UnpackParams::default(),
        )
        .expect("face upload");
        assert_eq!(tex.level_dims(2, 1), Some((3, 5)));
        assert_eq!(tex.level_dims(3, 1), None);
        assert_eq!(Texture::new(TextureTarget::Tex2D).level_dims(0, 0), None);
    }

    #[test]
    fn quad_lod_selects_mip_levels() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        solid_level(&mut tex, 0, 4, 4, [255, 0, 0, 255]);
        solid_level(&mut tex, 1, 2, 2, [0, 255, 0, 255]);
        solid_level(&mut tex, 2, 1, 1, [0, 0, 255, 255]);
        let state = SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };

        // One-texel UV derivative: rho = 1, LOD = 0, so mip 0.
        let u = Lane4::from_f32s(0.125, 0.375, 0.125, 0.375);
        let v = Lane4::from_f32s(0.125, 0.125, 0.375, 0.375);
        let out = tex.sample_2d(&state, u, v);
        assert_texel(
            [
                out[0].to_f32s()[0],
                out[1].to_f32s()[0],
                out[2].to_f32s()[0],
                out[3].to_f32s()[0],
            ],
            [255, 0, 0, 255],
        );

        // Four-texel UV derivative: rho = 16, LOD = 2, so mip 2.
        let u4 = Lane4::from_f32s(0.125, 1.125, 0.125, 1.125);
        let out = tex.sample_2d(&state, u4, v);
        assert_texel(
            [
                out[0].to_f32s()[0],
                out[1].to_f32s()[0],
                out[2].to_f32s()[0],
                out[3].to_f32s()[0],
            ],
            [0, 0, 255, 255],
        );
    }

    #[test]
    fn trilinear_blends_adjacent_levels() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        solid_level(&mut tex, 0, 4, 4, [255, 0, 0, 255]);
        solid_level(&mut tex, 1, 2, 2, [0, 255, 0, 255]);
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let out = tex.sample_2d_lod(
            &state,
            Lane4::splat_f32(0.5),
            Lane4::splat_f32(0.5),
            Lane4::splat_f32(0.5),
        );
        let r = out[0].to_f32s()[0];
        let g = out[1].to_f32s()[0];
        assert!((r - 0.5).abs() < 1e-3, "r = {r}");
        assert!((g - 0.5).abs() < 1e-3, "g = {g}");
    }

    #[test]
    fn sample_cube_all_faces() {
        let colors: [[u8; 4]; 6] = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [255, 0, 255, 255],
            [0, 255, 255, 255],
        ];
        let dirs: [(f32, f32, f32); 6] = [
            (1.0, 0.0, 0.0),
            (-1.0, 0.0, 0.0),
            (0.0, 1.0, 0.0),
            (0.0, -1.0, 0.0),
            (0.0, 0.0, 1.0),
            (0.0, 0.0, -1.0),
        ];
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for (face, color) in colors.iter().enumerate() {
            tex.upload_2d(
                face,
                0,
                1,
                1,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(color),
                UnpackParams::default(),
            )
            .expect("cube face");
        }
        assert_eq!(tex.mip_count(), 1);
        let state = SamplerState::default();
        for (face, (x, y, z)) in dirs.iter().enumerate() {
            let out = tex.sample_cube(
                &state,
                Lane4::splat_f32(*x),
                Lane4::splat_f32(*y),
                Lane4::splat_f32(*z),
            );
            let actual = [
                out[0].to_f32s()[0],
                out[1].to_f32s()[0],
                out[2].to_f32s()[0],
                out[3].to_f32s()[0],
            ];
            assert_texel(actual, colors[face]);
        }
    }

    #[test]
    fn bound_samplers_unbound_is_opaque_black() {
        let mut units = BoundSamplers::new();
        let black = units.sample_2d(0, Lane4::zero(), Lane4::zero());
        assert_eq!(black[0].to_f32s(), [0.0; 4]);
        assert_eq!(black[3].to_f32s(), [1.0; 4]);
        assert_eq!(units.texture_size_2d(0, 0), (1.0, 1.0));

        let tex = upload_rgba8(1, 1, &[255, 0, 0, 255]);
        assert!(units.bind(0, &tex, SamplerState::default()));
        assert!(!units.bind(MAX_SAMPLERS as u8, &tex, SamplerState::default()));
        let out = units.sample_2d(0, Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));
        assert_texel(
            [
                out[0].to_f32s()[0],
                out[1].to_f32s()[0],
                out[2].to_f32s()[0],
                out[3].to_f32s()[0],
            ],
            [255, 0, 0, 255],
        );
        assert_eq!(units.texture_size_2d(0, 0), (1.0, 1.0));
    }

    /// Builds a `width x height` RGBA8 texture with `r = x * 64` in every row.
    fn column_ramp(width: u32, height: u32) -> Texture {
        let mut bytes = Vec::new();
        for _ in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(&[(x * 64) as u8, 0, 0, 255]);
            }
        }
        upload_rgba8(width, height, &bytes)
    }

    /// Samples `sample_2d` with the same `u`/`v` in every lane and returns lane 0.
    fn sample_2d_at(tex: &Texture, state: &SamplerState, u: f32, v: f32) -> [f32; 4] {
        let out = tex.sample_2d(state, Lane4::splat_f32(u), Lane4::splat_f32(v));
        [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ]
    }

    /// Samples `sample_2d` for a full 2x2 quad, returning one color per lane.
    fn quad_sample(
        tex: &Texture,
        state: &SamplerState,
        us: [f32; 4],
        vs: [f32; 4],
    ) -> [[f32; 4]; 4] {
        let out = tex.sample_2d(
            state,
            Lane4::from_f32s(us[0], us[1], us[2], us[3]),
            Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]),
        );
        let c0 = out[0].to_f32s();
        let c1 = out[1].to_f32s();
        let c2 = out[2].to_f32s();
        let c3 = out[3].to_f32s();
        core::array::from_fn(|lane| [c0[lane], c1[lane], c2[lane], c3[lane]])
    }

    /// Same texels as a U8 level and as an F32 level, for fast-path diffing.
    fn paired_levels(width: u32, height: u32) -> (MipLevel, MipLevel) {
        let mut bytes = Vec::new();
        let mut floats = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let texel = [
                    ((x * 37 + y * 11) % 256) as u8,
                    ((x * 5 + y * 91) % 256) as u8,
                    ((x * 173 + y * 29) % 256) as u8,
                    ((x * 61 + y * 7) % 256) as u8,
                ];
                bytes.extend_from_slice(&texel);
                floats.extend(texel.iter().map(|b| from_u8(*b)));
            }
        }
        (
            MipLevel {
                width,
                height,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8(bytes),
            },
            MipLevel {
                width,
                height,
                depth: 1,
                format: TexFormat::Rgba32F,
                data: TexelData::F32(floats),
            },
        )
    }

    #[test]
    fn quad_lod_matches_lane_derivatives() {
        let quads = [
            ([0.125, 0.375, 0.125, 0.375], [0.125, 0.125, 0.375, 0.375]),
            ([0.0, 0.5, 0.25, 1.0], [0.75, 0.25, 0.0, 0.5]),
            ([1.5, -0.25, 0.0, 2.0], [-1.0, 0.5, 3.0, 0.125]),
        ];
        let (w, h) = (7u32, 5u32);
        let sx = Lane4::splat_f32(w as f32);
        let sy = Lane4::splat_f32(h as f32);
        for (us, vs) in quads {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            let dux = u.dfdx().mul(sx);
            let duy = u.dfdy().mul(sx);
            let dvx = v.dfdx().mul(sy);
            let dvy = v.dfdy().mul(sy);
            let rho_x = dux.mul(dux).add(dvx.mul(dvx));
            let rho_y = duy.mul(duy).add(dvy.mul(dvy));
            let expected = rho_x.max(rho_y).log2().mul(Lane4::splat_f32(0.5));
            assert_eq!(quad_lod(u, v, w, h).to_bits(), expected.to_bits());
        }
    }

    /// `implicit_lod` pays one inline `log2` of `rho_sq` and no `sqrt`, and its LOD stays inside
    /// `1e-4` of `f32::log2` (measured 1.9e-6, one ULP at magnitude 16) across `rho_sq` in
    /// `[1e-6, 1e6]`; zero, NaN and infinite coordinates all resolve to a finite level.
    #[test]
    fn implicit_lod_stays_within_a_mip_level_of_log2() {
        let state = SamplerState::default();
        let quad = |s: f32| {
            (
                Lane4::from_f32s(0.0, s, 0.0, s),
                Lane4::from_f32s(0.0, 0.0, s, s),
            )
        };
        // One-texel axes make `rho_sq` the squared spacing, so the LOD is exactly `log2(s)`.
        let mut worst = 0.0f32;
        let mut s = 1e-3f32;
        while s <= 1e3 {
            let (u, v) = quad(s);
            let lod = state.implicit_lod(u, v, 1, 1);
            worst = worst.max((lod - s.log2()).abs());
            s *= 1.000_976_6;
        }
        assert!(worst < 1e-4, "max implicit LOD error {worst}");

        // A constant coordinate has no derivative, so `rho_sq` is zero and the inline log2 clamps
        // to its `MIN_POSITIVE` answer instead of returning `-inf`.
        let flat = Lane4::splat_f32(0.5);
        assert_eq!(state.implicit_lod(flat, flat, 8, 8), -63.0);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let u = Lane4::from_f32s(0.0, bad, 0.0, bad);
            let lod = state.implicit_lod(u, u, 8, 8);
            assert!(lod.is_finite(), "{bad} produced {lod}");
        }
        let inf = Lane4::from_f32s(0.0, f32::INFINITY, 0.0, f32::INFINITY);
        assert_eq!(state.implicit_lod(inf, inf, 8, 8), 64.0);
    }

    /// The inline log2 must match `f32::log2` closely and be exact at powers of two.
    #[test]
    fn fast_log2_f32_matches_std_log2() {
        assert_eq!(fast_log2_f32(1.0), 0.0);
        assert_eq!(fast_log2_f32(2.0), 1.0);
        assert_eq!(fast_log2_f32(4.0), 2.0);
        assert_eq!(fast_log2_f32(1024.0), 10.0);
        // Zero, negatives and denormals clamp to `MIN_POSITIVE`; unlike `Lane4::log2`,
        // which returns `-inf` or NaN, this scalar helper only serves a finite rho.
        assert_eq!(fast_log2_f32(0.0), -126.0);
        assert_eq!(fast_log2_f32(-1.0), -126.0);
        assert_eq!(fast_log2_f32(1e-40), -126.0);
        for e in -126..=127 {
            assert_eq!(fast_log2_f32(2f32.powi(e)), e as f32, "2^{e}");
        }
        let mut worst = 0.0f32;
        let mut x = 1e-6f32;
        while x <= 1e6 {
            worst = worst.max((fast_log2_f32(x) - x.log2()).abs());
            x *= 1.000_976_6;
        }
        assert!(worst < 0.002, "max log2 error {worst}");
    }

    #[test]
    fn u8_fast_path_matches_reference_sampling() {
        let coords = [
            -1.5f32, -0.25, 0.0, 0.0625, 0.25, 0.5, 0.75, 0.999, 1.0, 1.25, 2.0, 3.5,
        ];
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for &(w, h) in &[(4u32, 4u32), (3, 5)] {
            let (fast, reference) = paired_levels(w, h);
            let TexelData::U8(bytes) = &fast.data else {
                unreachable!("u8 level")
            };
            for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
                for &wrap_s in &wraps {
                    for &wrap_t in &wraps {
                        for &s in &coords {
                            for &t in &coords {
                                let got =
                                    sample_level_u8(bytes, w, h, s, t, filter, wrap_s, wrap_t);
                                let want = sample_level(&reference, s, t, filter, wrap_s, wrap_t);
                                for ch in 0..4 {
                                    assert!(
                                        (got[ch] - want[ch]).abs() < 1e-6,
                                        "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} ({s}, {t}) \
                                         channel {ch}: {} vs {}",
                                        got[ch],
                                        want[ch]
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Four lanes sampled in one call must equal four single-lane fast-path calls.
    #[test]
    fn quad_u8_sampling_matches_per_lane_reference() {
        let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
        let us = [coords[0], coords[3], coords[6], coords[8]];
        let vs = [coords[1], coords[4], coords[7], coords[9]];
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for &(w, h) in &[(4u32, 4u32), (3, 5)] {
            let (level, _) = paired_levels(w, h);
            let TexelData::U8(bytes) = &level.data else {
                unreachable!("u8 level")
            };
            for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
                for &wrap_s in &wraps {
                    for &wrap_t in &wraps {
                        let quad = sample_level_quad(&level, us, vs, filter, wrap_s, wrap_t);
                        for lane in 0..4 {
                            let want = sample_level_u8(
                                bytes, w, h, us[lane], vs[lane], filter, wrap_s, wrap_t,
                            );
                            for ch in 0..4 {
                                let got = quad[ch].to_f32s()[lane];
                                let tol = if filter == FilterMode::Linear {
                                    FIXED_STEP
                                } else {
                                    0.0
                                };
                                assert_close(
                                    got,
                                    want[ch],
                                    tol,
                                    &format!(
                                        "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} lane {lane} \
                                         channel {ch}"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Replays `bilerp_rgba8_lane` in plain integer arithmetic and compares it with the f32
    /// bilinear reference: at most one 8-bit step, and exact at both endpoints.
    #[test]
    fn fixed_point_bilerp_matches_f32_within_one_step() {
        /// The integer formula, in `0.0..=1.0` units.
        fn replay(
            t00: [u8; 4],
            t10: [u8; 4],
            t01: [u8; 4],
            t11: [u8; 4],
            fx: f32,
            fy: f32,
        ) -> [f32; 4] {
            let (wx1, wy1) = (fixed_weight(fx) as u32, fixed_weight(fy) as u32);
            let (wx0, wy0) = (256 - wx1, 256 - wy1);
            core::array::from_fn(|c| {
                let top = t00[c] as u32 * wx0 + t10[c] as u32 * wx1;
                let bot = t01[c] as u32 * wx0 + t11[c] as u32 * wx1;
                (top * wy0 + bot * wy1) as f32 * INV_255_65536
            })
        }

        /// The f32 reference: two lerps in texel units, one scale at the end.
        fn reference(
            t00: [u8; 4],
            t10: [u8; 4],
            t01: [u8; 4],
            t11: [u8; 4],
            fx: f32,
            fy: f32,
        ) -> [f32; 4] {
            core::array::from_fn(|c| {
                let (a, b) = (t00[c] as f32, t10[c] as f32);
                let (d, e) = (t01[c] as f32, t11[c] as f32);
                let top = a + (b - a) * fx;
                let bot = d + (e - d) * fx;
                (top + (bot - top) * fy) * INV_255
            })
        }

        fn check(t: [[u8; 4]; 4], fx: f32, fy: f32) {
            let want = reference(t[0], t[1], t[2], t[3], fx, fy);
            let got = replay(t[0], t[1], t[2], t[3], fx, fy);
            // The production kernel must reproduce the integer replay bit for bit.
            let kernel = bilerp_rgba8_lane(
                u32::from_le_bytes(t[0]),
                u32::from_le_bytes(t[1]),
                u32::from_le_bytes(t[2]),
                u32::from_le_bytes(t[3]),
                fixed_weight(fx),
                fixed_weight(fy),
            )
            .mul(Lane4::splat_f32(INV_255_65536))
            .to_f32s();
            for c in 0..4 {
                let case = format!("{t:?} ({fx}, {fy}) channel {c}");
                assert_eq!(
                    kernel[c].to_bits(),
                    got[c].to_bits(),
                    "{case}: kernel vs replay"
                );
                assert_close(got[c], want[c], FIXED_STEP, &case);
            }
        }

        let quads = [
            [
                [0, 0, 0, 255],
                [255, 0, 0, 255],
                [0, 255, 0, 128],
                [255, 255, 255, 0],
            ],
            [[0; 4], [255; 4], [255; 4], [0; 4]],
            [[255; 4]; 4],
            [[0; 4]; 4],
        ];
        for fx in [0.0f32, 0.5, 0.999] {
            for fy in [0.0f32, 0.5, 0.999] {
                for t in quads {
                    check(t, fx, fy);
                }
            }
        }

        // `fx = 0` selects the left column, `fy = 1` the bottom row, matching f32 exactly.
        let q = [
            [10u8, 20, 30, 40],
            [50, 60, 70, 80],
            [90, 100, 110, 120],
            [130, 140, 150, 160],
        ];
        for (fx, fy, want) in [
            (0.0f32, 0.0f32, q[0]),
            (0.0, 1.0, q[2]),
            (1.0, 0.0, q[1]),
            (1.0, 1.0, q[3]),
        ] {
            let got = replay(q[0], q[1], q[2], q[3], fx, fy);
            for c in 0..4 {
                assert_eq!(
                    got[c].to_bits(),
                    (want[c] as f32 * INV_255).to_bits(),
                    "({fx}, {fy}) channel {c}"
                );
            }
        }

        fn xorshift(state: &mut u64) -> u64 {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            *state
        }
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..1000 {
            let texel = |v: u64| {
                [
                    (v >> 8) as u8,
                    (v >> 24) as u8,
                    (v >> 40) as u8,
                    (v >> 56) as u8,
                ]
            };
            let t = core::array::from_fn(|_| texel(xorshift(&mut seed)));
            let fx = (xorshift(&mut seed) >> 40) as f32 / 16_777_216.0;
            let fy = (xorshift(&mut seed) >> 40) as f32 / 16_777_216.0;
            check(t, fx, fy);
        }

        // Negative control: the horizontal weight must be the one `fx` selects, so swapping
        // it has to leave the bound by a wide margin.
        let ramp = [[0u8; 4], [255; 4], [0; 4], [255; 4]];
        let (fx, fy) = (0.25f32, 0.0f32);
        let want = reference(ramp[0], ramp[1], ramp[2], ramp[3], fx, fy);
        let swapped = replay(ramp[0], ramp[1], ramp[2], ramp[3], 1.0 - fx, fy);
        assert!(
            (swapped[0] - want[0]).abs() > FIXED_STEP,
            "negative control: swapped weight stayed within {FIXED_STEP}"
        );
    }

    /// The 2-pixel quad kernel must reproduce the scalar lane kernel bit for bit.
    #[test]
    fn bilerp_rgba8_quad_matches_lane_bit_for_bit() {
        fn check(p: [[u32; 4]; 4], wx: [i32; 4], wy: [i32; 4]) {
            let (p00, p10, p01, p11) = (p[0], p[1], p[2], p[3]);
            let got = bilerp_rgba8_quad(
                p00,
                p10,
                p01,
                p11,
                weight4(wx[0], wx[1], wx[2], wx[3]),
                weight4(wy[0], wy[1], wy[2], wy[3]),
            );
            for l in 0..4 {
                let want =
                    bilerp_rgba8_lane(p00[l], p10[l], p01[l], p11[l], wx[l] as i16, wy[l] as i16)
                        .to_f32s();
                for c in 0..4 {
                    let got = got[c].to_f32s()[l];
                    assert_eq!(
                        got.to_bits(),
                        want[c].to_bits(),
                        "{p:?} wx {wx:?} wy {wy:?} lane {l} channel {c}: {got} vs {}",
                        want[c]
                    );
                }
            }
        }

        let texel_sets: [[[u32; 4]; 4]; 4] = [
            [[0; 4]; 4],
            [[u32::MAX; 4]; 4],
            [
                [0x8040_2010, 0x0102_0304, 0xFEDC_BA98, 0x7F80_00FF],
                [0x0000_00FF, 0xFF00_0000, 0x00FF_00FF, 0xFF00_FF00],
                [0x1234_5678, 0x9ABC_DEF0, 0x0F0F_0F0F, 0xF0F0_F0F0],
                [0xDEAD_BEEF, 0xCAFE_BABE, 0x1357_9BDF, 0x2468_ACE0],
            ],
            [
                [0x0000_00FF, 0xFF00_0000, 0x00FF_00FF, 0xFF00_FF00],
                [0xFF; 4],
                [0x8040_2010, 0x0102_0304, 0xFEDC_BA98, 0x7F80_00FF],
                [0x1111_1111, 0x2222_2222, 0x4444_4444, 0x8888_8888],
            ],
        ];
        let weights = [
            [0, 0, 0, 0],
            [128, 128, 128, 128],
            [255, 255, 255, 255],
            [256, 256, 256, 256],
            [0, 128, 255, 256],
        ];
        for p in texel_sets {
            for wx in weights {
                for wy in weights {
                    check(p, wx, wy);
                }
            }
        }

        fn xorshift(state: &mut u64) -> u64 {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            *state
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..1000 {
            let p = core::array::from_fn(|_| core::array::from_fn(|_| xorshift(&mut seed) as u32));
            let wx = core::array::from_fn(|_| (xorshift(&mut seed) % 257) as i32);
            let wy = core::array::from_fn(|_| (xorshift(&mut seed) % 257) as i32);
            check(p, wx, wy);
        }

        // Negative control: a horizontal weight swap must move an asymmetric blend.
        let p = [[0u32; 4], [u32::MAX; 4], [0; 4], [u32::MAX; 4]];
        let left = bilerp_rgba8_quad(
            p[0],
            p[1],
            p[2],
            p[3],
            weight4(64, 64, 64, 64),
            weight4(0, 0, 0, 0),
        );
        let right = bilerp_rgba8_quad(
            p[0],
            p[1],
            p[2],
            p[3],
            weight4(192, 192, 192, 192),
            weight4(0, 0, 0, 0),
        );
        assert_ne!(
            left[0].to_f32s()[0].to_bits(),
            right[0].to_f32s()[0].to_bits()
        );
    }

    /// The inline trunc form must match `f32::round` for every non-negative LOD.
    #[test]
    fn nearest_level_matches_f32_round() {
        let max = 3;
        let values = [
            0.0f32, 0.25, 0.49999997, 0.5, 0.50000006, 0.75, 1.0, 1.4999999, 1.5, 2.5, 2.9999998,
            3.0, 3.5, 10.0, 1e9,
        ];
        for l in values {
            let want = (l.min(max as f32).round() as usize).min(max);
            assert_eq!(nearest_level(l, max), want, "lod {l}");
            let (lo, hi, frac) = mip_levels(l, MipFilterMode::Nearest, max);
            assert_eq!((lo, hi, frac), (want, want, 0.0), "mip {l}");
        }
        // `lod <= 0` and non-finite LODs select level 0 without rounding.
        for l in [
            0.0f32,
            -0.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            assert_eq!(nearest_level(l, max), 0, "lod {l}");
        }
    }

    /// Pushes one textured `Rgba32F` level, so comparisons need no U8 normalization slack.
    fn push_float_level(tex: &mut Texture, width: u32, height: u32) {
        let mut floats = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let rgba = [
                    (x as f32) * 0.0625,
                    (y as f32) * 0.0625,
                    ((x + y) % 4) as f32 * 0.25,
                    1.0,
                ];
                floats.extend(rgba);
            }
        }
        tex.faces[0].push(MipLevel {
            width,
            height,
            depth: 1,
            format: TexFormat::Rgba32F,
            data: TexelData::F32(floats),
        });
    }

    /// Pushes one textured `Rgba16F` level, encoded through `f32_to_f16`.
    fn push_f16_level(tex: &mut Texture, width: u32, height: u32) {
        let mut halves = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let rgba = [
                    (x as f32) * 0.0625 - 0.5,
                    (y as f32) * 0.0625,
                    ((x + y) % 4) as f32 * 0.25,
                    if (x + y) % 3 == 0 { 0.0 } else { 1.0 },
                ];
                halves.extend(rgba.map(f32_to_f16));
            }
        }
        tex.faces[0].push(MipLevel {
            width,
            height,
            depth: 1,
            format: TexFormat::Rgba16F,
            data: TexelData::F16(halves),
        });
    }

    /// Near-uniform LODs must take the whole-quad path and still match `sample_face_lod`.
    #[test]
    fn sample_2d_lod_near_uniform_matches_per_lane_reference() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut tex, 8, 8);
        push_float_level(&mut tex, 4, 4);
        push_float_level(&mut tex, 2, 2);
        // Barycentric rounding moves the lanes by one ULP, never by a whole mip level.
        let lods = [0.4999999f32, 0.5, 0.5000001, 0.5];
        let lod = Lane4::from_f32s(lods[0], lods[1], lods[2], lods[3]);
        let us = [0.13, 0.37, 0.61, 0.89];
        let vs = [0.21, 0.43, 0.67, 0.93];
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::MirroredRepeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
        ];
        for state in states {
            let quad = tex.sample_2d_lod(&state, u, v, lod);
            for lane in 0..4 {
                let want = tex.sample_face_lod(0, us[lane], vs[lane], lods[lane], &state);
                for ch in 0..4 {
                    let got = quad[ch].to_f32s()[lane];
                    assert_eq!(
                        got.to_bits(),
                        want[ch].to_bits(),
                        "{state:?} lane {lane} channel {ch}: {got} vs {}",
                        want[ch]
                    );
                }
            }
        }
        // Lanes that floor to different levels must still match the per-lane fallback.
        let split = [0.9999f32, 1.0001, 0.9999, 1.0001];
        let split_lod = Lane4::from_f32s(split[0], split[1], split[2], split[3]);
        for state in states {
            let quad = tex.sample_2d_lod(&state, u, v, split_lod);
            for lane in 0..4 {
                let want = tex.sample_face_lod(0, us[lane], vs[lane], split[lane], &state);
                for ch in 0..4 {
                    let got = quad[ch].to_f32s()[lane];
                    assert_eq!(
                        got.to_bits(),
                        want[ch].to_bits(),
                        "split {state:?} lane {lane} channel {ch}: {got} vs {}",
                        want[ch]
                    );
                }
            }
        }
    }

    /// The U8 quad path keeps the same LOD choice; only normalization rounding may differ.
    #[test]
    fn sample_2d_lod_near_uniform_matches_u8_reference() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        for level in 0..3u32 {
            let size = 8u32 >> level;
            let TexelData::U8(bytes) = paired_levels(size, size).0.data else {
                unreachable!("paired_levels returns u8")
            };
            tex.upload_2d(
                0,
                level as usize,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("u8 level");
        }
        let lods = [0.4999999f32, 0.5, 0.5000001, 0.5];
        let lod = Lane4::from_f32s(lods[0], lods[1], lods[2], lods[3]);
        let us = [0.13, 0.37, 0.61, 0.89];
        let vs = [0.21, 0.43, 0.67, 0.93];
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let quad = tex.sample_2d_lod(&state, u, v, lod);
        for lane in 0..4 {
            let want = tex.sample_face_lod(0, us[lane], vs[lane], lods[lane], &state);
            for ch in 0..4 {
                let got = quad[ch].to_f32s()[lane];
                assert_close(
                    got,
                    want[ch],
                    FIXED_STEP,
                    &format!("lane {lane} channel {ch}"),
                );
            }
        }
    }

    #[test]
    fn sample_2d_without_mip_filter_samples_level_zero() {
        let tex = column_ramp(4, 4);
        let nearest = nearest_state(WrapMode::ClampToEdge);
        let us = [0.125, 0.375, 0.125, 0.375];
        let vs = [0.125, 0.125, 0.375, 0.375];
        let got = quad_sample(&tex, &nearest, us, vs);
        assert_texel(got[0], [0, 0, 0, 255]);
        assert_texel(got[1], [64, 0, 0, 255]);
        assert_texel(got[2], [0, 0, 0, 255]);
        assert_texel(got[3], [64, 0, 0, 255]);

        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..nearest
        };
        // u = 0.3125 lands at x = 0.75, so bilinear taps texels 0 and 1 at 0.75.
        for lane in quad_sample(&tex, &linear, [0.3125; 4], [0.5; 4]) {
            assert_eq!(red_u8(lane), 48);
            assert_eq!(lane[3], 1.0);
        }
    }

    #[test]
    fn sample_2d_mixed_filters_select_by_rho() {
        let tex = column_ramp(4, 4);
        let state = SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        // Only lane 0 has a zero gradient; the rest magnify past one texel per pixel.
        let us = [0.3125, 0.3125, 0.3125, 0.8125];
        let got = quad_sample(&tex, &state, us, [0.5; 4]);
        assert_eq!(red_u8(got[0]), 48);
        assert_eq!(red_u8(got[1]), 64);
        assert_eq!(red_u8(got[2]), 64);
        assert_eq!(red_u8(got[3]), 192);
    }

    #[test]
    fn sample_2d_trilinear_blends_adjacent_levels() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        solid_level(&mut tex, 0, 4, 4, [255, 0, 0, 255]);
        solid_level(&mut tex, 1, 2, 2, [0, 255, 0, 255]);
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        // A sqrt(2)-texel quad step gives rho = 2, so the derived LOD is 0.5.
        let step = core::f32::consts::SQRT_2 / 4.0;
        let us = [0.125, 0.125 + step, 0.125, 0.125 + step];
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::splat_f32(0.125);
        let derived = tex.sample_2d(&state, u, v);
        let explicit = tex.sample_2d_lod(&state, u, v, Lane4::splat_f32(0.5));
        for channel in 0..4 {
            for lane in 0..4 {
                let (a, b) = (
                    derived[channel].to_f32s()[lane],
                    explicit[channel].to_f32s()[lane],
                );
                assert!(
                    (a - b).abs() < 1e-3,
                    "channel {channel} lane {lane}: {a} vs {b}"
                );
            }
        }
        for lane in quad_sample(&tex, &state, us, [0.125; 4]) {
            assert!((lane[0] - 0.5).abs() < 1e-3, "r = {}", lane[0]);
            assert!((lane[1] - 0.5).abs() < 1e-3, "g = {}", lane[1]);
            assert_eq!(lane[3], 1.0);
        }
    }

    #[test]
    fn sample_2d_wrap_modes_pot_and_npot() {
        let nearest = |wrap_s| SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Nearest,
            wrap_s,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let linear = |wrap_s| SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..nearest(wrap_s)
        };
        let pot = column_ramp(4, 4);
        assert_eq!(
            red_u8(sample_2d_at(&pot, &nearest(WrapMode::Repeat), 1.25, 0.5)),
            64
        );
        assert_eq!(
            red_u8(sample_2d_at(&pot, &nearest(WrapMode::Repeat), -0.25, 0.5)),
            192
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &pot,
                &nearest(WrapMode::ClampToEdge),
                1.25,
                0.5
            )),
            192
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &pot,
                &nearest(WrapMode::ClampToEdge),
                -0.25,
                0.5
            )),
            0
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &pot,
                &nearest(WrapMode::MirroredRepeat),
                1.25,
                0.5
            )),
            128
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &pot,
                &nearest(WrapMode::MirroredRepeat),
                -0.25,
                0.5
            )),
            0
        );
        assert_eq!(
            red_u8(sample_2d_at(&pot, &linear(WrapMode::Repeat), 1.25, 0.5)),
            32
        );
        assert_eq!(
            red_u8(sample_2d_at(&pot, &linear(WrapMode::Repeat), -0.25, 0.5)),
            160
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &pot,
                &linear(WrapMode::MirroredRepeat),
                -0.25,
                0.5
            )),
            32
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &pot,
                &linear(WrapMode::ClampToEdge),
                -0.25,
                0.5
            )),
            0
        );

        let npot = column_ramp(3, 3);
        assert_eq!(
            red_u8(sample_2d_at(&npot, &nearest(WrapMode::Repeat), 1.5, 0.5)),
            64
        );
        assert_eq!(
            red_u8(sample_2d_at(&npot, &nearest(WrapMode::Repeat), -0.25, 0.5)),
            128
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &npot,
                &nearest(WrapMode::ClampToEdge),
                1.5,
                0.5
            )),
            128
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &npot,
                &nearest(WrapMode::MirroredRepeat),
                1.5,
                0.5
            )),
            64
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &npot,
                &nearest(WrapMode::MirroredRepeat),
                -0.25,
                0.5
            )),
            0
        );
        assert_eq!(
            red_u8(sample_2d_at(&npot, &linear(WrapMode::Repeat), 1.5, 0.5)),
            64
        );
        assert_eq!(
            red_u8(sample_2d_at(
                &npot,
                &linear(WrapMode::MirroredRepeat),
                -0.25,
                0.5
            )),
            16
        );
    }

    /// NEAREST takes `floor(frac(u) * w)` (ES 3.0 §3.8.10.1), so REPEAT never shifts a texel.
    #[test]
    fn nearest_repeat_samples_the_texel_containing_the_coordinate() {
        let red = [255u8, 0, 0, 255];
        let blue = [0u8, 0, 255, 255];
        let strip = [red, red, blue, red, red, blue, red, red];
        let tex = upload_rgba8(8, 1, &strip.concat());
        let nearest = nearest_state(WrapMode::Repeat);
        // Chrome's strip for `u = 0.0, 0.125, ... , 0.875`, repeated over the next period.
        let expected = [true, true, false, true, true, false, true, true];
        let lit = |u: f32| red_u8(sample_2d_at(&tex, &nearest, u, 0.5)) > 127;
        for (i, want) in expected.iter().enumerate() {
            let u = i as f32 / 8.0;
            assert_eq!(lit(u), *want, "u = {u}");
            assert_eq!(lit(u + 1.0), *want, "u = {}", u + 1.0);
        }
        // `frac(u) = u - floor(u)` keeps whole texels for negative coordinates too.
        assert_eq!(red_u8(sample_2d_at(&tex, &nearest, -1.0, 0.5)), 255);
        assert_eq!(red_u8(sample_2d_at(&tex, &nearest, -0.125, 0.5)), 255);
        assert_eq!(red_u8(sample_2d_at(&tex, &nearest, -0.375, 0.5)), 0);
        // The 16-wide batch takes the same taps as the per-quad path.
        let mut out = [Lane16::zero(); 4];
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, nearest));
        let us = Lane16::from_array(core::array::from_fn(|i| i as f32 / 8.0));
        bound.sample_2d_16(
            0,
            &us,
            &Lane16::splat_f32(0.5),
            &Lane16::all_ones(),
            &mut out,
        );
        for (i, got) in out[0].to_array().iter().enumerate() {
            let u = i as f32 / 8.0;
            assert_eq!(
                red_u8(sample_2d_at(&tex, &nearest, u, 0.5)),
                red_u8([*got, 0.0, 0.0, 0.0]),
                "u = {u}"
            );
        }
        // Negative control: LINEAR keeps its half-texel offset and is untouched.
        let ramp: Vec<u8> = (0..8u8).flat_map(|x| [x * 32, 0, 0, 255]).collect();
        let ramp = upload_rgba8(8, 1, &ramp);
        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..nearest
        };
        assert_eq!(red_u8(sample_2d_at(&ramp, &linear, 0.5, 0.5)), 112);
        assert_eq!(red_u8(sample_2d_at(&ramp, &nearest, 0.5, 0.5)), 128);
    }

    /// Level-0-only samplers skip the LOD; they must match an explicit-LOD sample exactly.
    #[test]
    fn single_level_fast_path_matches_explicit_lod() {
        let mut single = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut single, 8, 8);
        let mut multi = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut multi, 8, 8);
        push_float_level(&mut multi, 4, 4);
        push_float_level(&mut multi, 2, 2);

        // Interior, edge, wrap-crossing, and degenerate (uniform) quads.
        let quads = [
            ([0.1, 0.35, 0.1, 0.35], [0.1, 0.1, 0.35, 0.35]),
            ([0.0, 0.5, 0.25, 1.0], [0.75, 0.25, 0.0, 0.5]),
            ([1.25, -0.25, 0.5, 2.0], [-0.5, 1.5, 0.0, 0.75]),
            ([0.5, 0.5, 0.5, 0.5], [0.5, 0.5, 0.5, 0.5]),
            ([0.999, 1.001, 0.999, 1.001], [0.0, 0.0, 1.0, 1.0]),
        ];
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        let filters = [
            (
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Nearest,
                FilterMode::Nearest,
                MipFilterMode::Nearest,
            ),
            (
                FilterMode::Linear,
                FilterMode::Nearest,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Nearest,
                FilterMode::Linear,
                MipFilterMode::Nearest,
            ),
            (FilterMode::Linear, FilterMode::Linear, MipFilterMode::None),
            (FilterMode::Linear, FilterMode::Nearest, MipFilterMode::None),
        ];
        for tex in [&single, &multi] {
            let (w, h) = tex.base_dims();
            for &(us, vs) in &quads {
                let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
                let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
                let lod = quad_lod(u, v, w, h);
                for &(min_filter, mag_filter, mip_filter) in &filters {
                    for &wrap_s in &wraps {
                        for &wrap_t in &wraps {
                            let state = SamplerState {
                                min_filter,
                                mag_filter,
                                mip_filter,
                                wrap_s,
                                wrap_t,
                                ..SamplerState::default()
                            };
                            let fast = tex.sample_2d(&state, u, v);
                            let explicit = tex.sample_2d_lod(&state, u, v, lod);
                            for ch in 0..4 {
                                assert_eq!(
                                    fast[ch].to_bits(),
                                    explicit[ch].to_bits(),
                                    "{state:?} channel {ch} quad {us:?}/{vs:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// A mixed min/mag sampler flips from mag to min exactly when rho crosses one.
    #[test]
    fn mixed_filter_switches_at_rho_one() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut tex, 8, 8);
        let level = &tex.faces[0][0];
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        // A one-texel u step gives rho = 1; slightly larger minifies, smaller magnifies.
        let cases: [([f32; 4], bool); 3] = [
            ([0.25, 0.375, 0.25, 0.375], true),
            ([0.25, 0.376, 0.25, 0.376], false),
            ([0.25, 0.374, 0.25, 0.374], true),
        ];
        for mip_filter in [MipFilterMode::Linear, MipFilterMode::None] {
            let state = SamplerState {
                mip_filter,
                ..state
            };
            for (us, magnifies) in cases {
                let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
                let out = tex.sample_2d(&state, u, Lane4::splat_f32(0.25));
                let filter = if magnifies {
                    FilterMode::Nearest
                } else {
                    FilterMode::Linear
                };
                for lane in 0..4 {
                    let want = sample_level(
                        level,
                        us[lane],
                        0.25,
                        filter,
                        WrapMode::ClampToEdge,
                        WrapMode::ClampToEdge,
                    );
                    for ch in 0..4 {
                        let got = out[ch].to_f32s()[lane];
                        assert_eq!(
                            got.to_bits(),
                            want[ch].to_bits(),
                            "{state:?} us {us:?} lane {lane} channel {ch}"
                        );
                    }
                }
            }
        }
    }

    /// U8 fast paths match the explicit-LOD dispatch after quantization on a mixed quad.
    #[test]
    fn single_level_u8_fast_path_matches_explicit_lod_bytes() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        let TexelData::U8(bytes) = paired_levels(8, 8).0.data else {
            unreachable!("paired_levels returns u8")
        };
        tex.upload_2d(
            0,
            0,
            8,
            8,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("u8 level");
        // Lanes 1-3 minify while lane 0 magnifies, exercising the mixed dispatch.
        let us = [0.5, 0.5, 0.5, 0.9];
        let vs = [0.5, 0.5, 0.5, 0.5];
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        let lod = quad_lod(u, v, 8, 8);
        for (min_filter, mag_filter, mip_filter) in [
            (
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Linear,
                FilterMode::Nearest,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Nearest,
                FilterMode::Linear,
                MipFilterMode::Nearest,
            ),
        ] {
            let state = SamplerState {
                min_filter,
                mag_filter,
                mip_filter,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let fast = tex.sample_2d(&state, u, v);
            let explicit = tex.sample_2d_lod(&state, u, v, lod);
            for ch in 0..4 {
                assert_eq!(
                    fast[ch].to_u8x4(),
                    explicit[ch].to_u8x4(),
                    "{state:?} channel {ch}"
                );
            }
        }
    }

    /// Builds a six-face cube of `size x size` textured U8 level-0 faces.
    fn textured_cube(size: u32) -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for levels in &mut tex.faces {
            let (level, _) = paired_levels(size, size);
            levels.push(level);
        }
        tex
    }

    /// A faithful copy of `sample_cube`'s explicit-LOD path, used as the reference.
    fn cube_explicit_lod(
        tex: &Texture,
        state: &SamplerState,
        xs: [f32; 4],
        ys: [f32; 4],
        zs: [f32; 4],
    ) -> [Lane4; 4] {
        let (w, h) = tex.base_dims();
        let mut faces = [0usize; 4];
        let mut ss = [0.0f32; 4];
        let mut ts = [0.0f32; 4];
        for lane in 0..4 {
            let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
            faces[lane] = face;
            ss[lane] = s;
            ts[lane] = t;
        }
        let s_lane = Lane4::from_f32s(ss[0], ss[1], ss[2], ss[3]);
        let t_lane = Lane4::from_f32s(ts[0], ts[1], ts[2], ts[3]);
        let ls = quad_lod(s_lane, t_lane, w, h).to_f32s();
        let mut out = [[0.0f32; 4]; 4];
        for lane in 0..4 {
            let c = tex.sample_face_lod(faces[lane], ss[lane], ts[lane], ls[lane], state);
            for (dst, src) in out.iter_mut().zip(c) {
                dst[lane] = src;
            }
        }
        lanes_from(out)
    }

    /// POT masks, NPOT `rem_euclid`, clamp and mirror must match the scalar path for
    /// negative, fractional and large UVs under both filters.
    #[test]
    fn quad_u8_fast_path_matches_scalar_for_large_uvs() {
        let coords: [f32; 17] = [
            -1_000_000.25,
            -123_456.75,
            -3.5,
            -1.5,
            -0.25,
            0.0,
            0.0625,
            1.0 / 3.0,
            0.5,
            0.75,
            0.999,
            1.0,
            1.25,
            2.0,
            3.5,
            123_456.75,
            1_000_000.25,
        ];
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for &(w, h) in &[(4u32, 4u32), (8, 2), (3, 5), (7, 3)] {
            let (level, _) = paired_levels(w, h);
            let TexelData::U8(bytes) = &level.data else {
                unreachable!("u8 level")
            };
            for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
                for &wrap_s in &wraps {
                    for &wrap_t in &wraps {
                        for &s in &coords {
                            for &t in &coords {
                                let quad = sample_level_u8_quad(
                                    bytes, w, h, [s; 4], [t; 4], filter, wrap_s, wrap_t,
                                );
                                let want =
                                    sample_level_u8(bytes, w, h, s, t, filter, wrap_s, wrap_t);
                                let tol = if filter == FilterMode::Linear {
                                    FIXED_STEP
                                } else {
                                    0.0
                                };
                                for ch in 0..4 {
                                    for lane in 0..4 {
                                        assert_close(
                                            quad[ch].to_f32s()[lane],
                                            want[ch],
                                            tol,
                                            &format!(
                                                "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} \
                                                 ({s}, {t}) lane {lane} channel {ch}"
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// The 16-wide NPOT kernels must agree with the scalar `axis_taps` reference on every
    /// edge coordinate, for odd dimensions and both filters, on host and `wasm32-wasip1`.
    #[test]
    fn npot_batch_matches_scalar_axis_taps_for_odd_dims_and_edge_coords() {
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for &(w, h) in &[(3u32, 5u32), (7, 3), (17, 9), (360, 1)] {
            let tex = gradient(w, h);
            let TexelData::U8(bytes) = &tex.faces[0][0].data else {
                unreachable!("u8 level")
            };
            let pts: [(f32, f32); 9] = [
                (-2.5, -2.5),
                (-1.0, -1.0),
                (-1e-7, -1e-7),
                (-0.0, 0.0),
                (0.0, -0.0),
                (0.5 / w as f32, 0.5 / h as f32),
                (1.0 - 0.5 / w as f32, 1.0 - 0.5 / h as f32),
                (1.0, 1.0),
                (2.5, 2.5),
            ];
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for wrap_s in wraps {
                    for wrap_t in wraps {
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        for chunk in pts.chunks(4) {
                            let u = lanes16(&core::array::from_fn::<[f32; 4], 4, _>(|q| {
                                [chunk.get(q).map_or(0.0, |p| p.0); 4]
                            }));
                            let v = lanes16(&core::array::from_fn::<[f32; 4], 4, _>(|q| {
                                [chunk.get(q).map_or(0.0, |p| p.1); 4]
                            }));
                            let mut batch = [Lane16::zero(); 4];
                            let mut batch_lod = [Lane16::zero(); 4];
                            bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                            bound.sample_2d_lod_16(
                                0,
                                &u,
                                &v,
                                &Lane16::zero(),
                                &Lane16::all_ones(),
                                &mut batch_lod,
                            );
                            for (q, &(s, t)) in chunk.iter().enumerate() {
                                let want =
                                    sample_level_u8(bytes, w, h, s, t, filter, wrap_s, wrap_t);
                                let tol = if filter == FilterMode::Linear {
                                    FIXED_STEP
                                } else {
                                    0.0
                                };
                                for c in 0..4 {
                                    let case = format!(
                                        "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} ({s}, {t}) q{q} c{c}"
                                    );
                                    assert_close(batch[c].0[q].to_f32s()[0], want[c], tol, &case);
                                    assert_close(
                                        batch_lod[c].0[q].to_f32s()[0],
                                        want[c],
                                        tol,
                                        &case,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// The NPOT tap rule must reproduce `axis_taps` exactly: same indices, same fraction.
    #[test]
    fn npot_tap_rules_match_scalar_axis_taps_across_edge_coords() {
        let coords = [
            -3.9f32,
            -2.5,
            -1.0,
            -1e-7,
            -0.0,
            0.0,
            0.5 / 360.0,
            1.0 - 0.5 / 360.0,
            1.0,
            2.5,
            3.9,
        ];
        for &size in &[1u32, 3, 5, 7, 17, 360, 640] {
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                let axis = axis_wrap(size, wrap);
                let rule = TapRule::from_axis(axis);
                for &c in &coords {
                    let Some((t0, t1, fr)) = fast_taps_rule(rule, Lane4::splat_f32(c)) else {
                        // Past the bounded fold the exact scalar path takes over.
                        assert!(c.abs() > 1.0, "{size} {wrap:?} {c} left the fast path");
                        continue;
                    };
                    let want = axis_taps(axis, c, size);
                    let case = format!("{size} {wrap:?} {c}");
                    assert_eq!(tap_array(t0)[0], want.0, "{case} left tap");
                    assert_eq!(tap_array(t1)[0], want.1, "{case} right tap");
                    // Between equal taps the fraction cannot change the sample; the one-texel
                    // mirrored axis keeps the pre-existing POT convention there.
                    if want.0 != want.1 {
                        assert!((fr.to_f32s()[0] - want.2).abs() <= 1e-6, "{case} frac");
                    }
                }
            }
        }
    }

    /// The NPOT/array/upload fast paths must actually be selected, not just agree when the
    /// scalar fallback runs: one assertion per resolver the routers call.
    #[test]
    fn fast_path_resolvers_select_the_wide_kernels() {
        let state = SamplerState::default();
        // `sample_2d_16` routes on `any_fast_level`: NPOT for 3x5, POT for 4x4, none for sRGB.
        let npot = gradient(3, 5);
        let pot = gradient(4, 4);
        assert!(matches!(
            any_fast_level(&npot.faces[0][0], &state),
            Some(FastLevel::Npot(_))
        ));
        assert!(matches!(
            any_fast_level(&pot.faces[0][0], &state),
            Some(FastLevel::Pot(_))
        ));
        let srgb = upload_rgba8(3, 5, &[0u8; 60]);
        let mut srgb = srgb;
        srgb.faces[0][0].format = TexFormat::Srgb8Alpha8;
        assert!(
            any_fast_level(&srgb.faces[0][0], &state).is_none(),
            "sRGB decodes per texel"
        );
        // `sample_array_batch` routes on `uniform_array_layer`.
        let uniform = Lane16::splat_f32(1.0);
        let mixed = Lane16::from_array(core::array::from_fn(|i| (i % 3) as f32));
        assert_eq!(uniform_array_layer(&uniform, 0xF, 3), Some(1));
        assert_eq!(uniform_array_layer(&mixed, 0xF, 3), None);
        // `upload_2d_src` routes on `direct_upload`, one `None` per transform it must decode.
        let bytes = [7u8; 16];
        let plain = UnpackParams::default();
        assert!(direct_upload(
            2,
            2,
            TexFormat::Rgba8,
            SrcFormat::Rgba,
            TexDataType::UnsignedByte,
            Some(&bytes),
            plain,
            false
        )
        .is_some());
        for unpack in [
            UnpackParams {
                flip_y: true,
                ..plain
            },
            UnpackParams {
                premultiply_alpha: true,
                ..plain
            },
            UnpackParams {
                row_length: 3,
                ..plain
            },
            UnpackParams {
                skip_pixels: 1,
                ..plain
            },
            UnpackParams {
                skip_rows: 1,
                ..plain
            },
        ] {
            let got = direct_upload(
                2,
                2,
                TexFormat::Rgba8,
                SrcFormat::Rgba,
                TexDataType::UnsignedByte,
                Some(&bytes),
                unpack,
                false,
            );
            assert!(got.is_none(), "{unpack:?} must decode");
        }
        // A 2D upload ignores the 3D-only image state, so the contiguous copy still applies.
        for unpack in [
            UnpackParams {
                image_height: 8,
                ..plain
            },
            UnpackParams {
                skip_images: 1,
                ..plain
            },
        ] {
            assert!(
                direct_upload(
                    2,
                    2,
                    TexFormat::Rgba8,
                    SrcFormat::Rgba,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    unpack,
                    false
                )
                .is_some(),
                "{unpack:?} is ignored on a 2D upload"
            );
            // Negative control: the same state forces the 3D decoder to walk images.
            assert!(
                direct_upload(
                    2,
                    2,
                    TexFormat::Rgba8,
                    SrcFormat::Rgba,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    unpack,
                    true
                )
                .is_none(),
                "{unpack:?} must decode a 3D upload"
            );
        }
        assert!(
            direct_upload(
                2,
                2,
                TexFormat::Rgba8,
                SrcFormat::Rgb,
                TexDataType::UnsignedByte,
                Some(&bytes),
                plain,
                false
            )
            .is_none(),
            "a non-RGBA source expands channels"
        );
    }

    /// A short buffer must keep the zero-filling path: no panic, same as the scalar reference.
    #[test]
    fn truncated_u8_level_falls_back_to_zero_fill() {
        // Two texels for a 4x4 level, so every tap past index 1 reads as zero.
        let bytes = [255u8, 0, 0, 255, 0, 255, 0, 255];
        for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
            let quad = sample_level_u8_quad(
                &bytes,
                4,
                4,
                [0.5; 4],
                [0.5; 4],
                filter,
                WrapMode::Repeat,
                WrapMode::Repeat,
            );
            let want = sample_level_u8(
                &bytes,
                4,
                4,
                0.5,
                0.5,
                filter,
                WrapMode::Repeat,
                WrapMode::Repeat,
            );
            for ch in 0..4 {
                assert_eq!(
                    quad[ch].to_bits(),
                    [want[ch].to_bits(); 4],
                    "{filter:?} channel {ch}"
                );
            }
        }
    }

    /// The non-mipmapped cube fast path must equal the explicit-LOD path it replaces.
    #[test]
    fn cube_non_mipmapped_fast_path_matches_explicit_lod() {
        let tex = textured_cube(4);
        let directions: [([f32; 4], [f32; 4], [f32; 4]); 3] = [
            (
                [1.0, -1.0, 0.5, -0.5],
                [0.25, 0.75, -0.25, 0.5],
                [1.5, -0.5, 0.0, 2.0],
            ),
            (
                [0.1, 0.2, 0.3, 0.4],
                [-0.4, -0.3, -0.2, -0.1],
                [0.9, -0.9, 0.5, -0.5],
            ),
            (
                [1e3, -1e3, 0.5, -0.5],
                [0.0, 0.0, 1e3, -1e3],
                [1.0, 1.0, 0.0, 0.0],
            ),
        ];
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        let filters = [
            (FilterMode::Nearest, FilterMode::Nearest),
            (FilterMode::Linear, FilterMode::Linear),
            (FilterMode::Nearest, FilterMode::Linear),
            (FilterMode::Linear, FilterMode::Nearest),
        ];
        for &(min_filter, mag_filter) in &filters {
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let state = SamplerState {
                        min_filter,
                        mip_filter: MipFilterMode::None,
                        mag_filter,
                        wrap_s,
                        wrap_t,
                        ..SamplerState::default()
                    };
                    for (xs, ys, zs) in directions {
                        let got = tex.sample_cube(
                            &state,
                            Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
                            Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
                            Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
                        );
                        let want = cube_explicit_lod(&tex, &state, xs, ys, zs);
                        let tol = if min_filter == FilterMode::Linear
                            || mag_filter == FilterMode::Linear
                        {
                            FIXED_STEP
                        } else {
                            0.0
                        };
                        for ch in 0..4 {
                            for lane in 0..4 {
                                assert_close(
                                    got[ch].to_f32s()[lane],
                                    want[ch].to_f32s()[lane],
                                    tol,
                                    &format!(
                                        "{state:?} dir {xs:?}/{ys:?}/{zs:?} lane {lane} \
                                         channel {ch}"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// A mip filter must still select mip 1 when the fast path does not apply.
    #[test]
    fn cube_mipmapped_sampling_still_selects_levels() {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for levels in &mut tex.faces {
            levels.push(MipLevel {
                width: 8,
                height: 8,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8([255u8, 0, 0, 255].repeat(64)),
            });
            levels.push(MipLevel {
                width: 4,
                height: 4,
                depth: 1,
                format: TexFormat::Rgba8,
                data: TexelData::U8([0u8, 255, 0, 255].repeat(16)),
            });
        }
        let state = SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        // All four directions stay on +Z; rx spans enough of the 8-texel face to reach mip 1.
        let xs = [-0.2, 0.0, 0.2, 0.24];
        let out = tex.sample_cube(
            &state,
            Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
            Lane4::zero(),
            Lane4::splat_f32(0.25),
        );
        let lane0 = [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ];
        assert_texel(lane0, [0, 255, 0, 255]);
    }

    /// Opaque ramp with a full box-filtered mip chain, so LOD changes pick distinct texels.
    fn mipmapped_ramp(size: u32) -> Texture {
        let mut bytes = Vec::new();
        for y in 0..size {
            for x in 0..size {
                let rgba = [((x * 17) % 256) as u8, ((y * 29) % 256) as u8, 64, 255];
                bytes.extend_from_slice(&rgba);
            }
        }
        let mut tex = upload_rgba8(size, size, &bytes);
        tex.generate_mipmaps();
        tex
    }

    /// Six textured cube faces with three levels each, distinct per face and level.
    fn mipmapped_cube(size: u32) -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for levels in &mut tex.faces {
            let (mut w, mut h) = (size, size);
            for _ in 0..3 {
                let (level, _) = paired_levels(w, h);
                levels.push(level);
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
        }
        tex
    }

    /// A 2x2 direction grid on one cube face: `a` steps in x, `b` steps in y.
    fn face_quad(
        face: usize,
        a0: f32,
        b0: f32,
        da: f32,
        db: f32,
    ) -> ([f32; 4], [f32; 4], [f32; 4]) {
        let a = [a0, a0 + da, a0, a0 + da];
        let b = [b0, b0, b0 + db, b0 + db];
        let mut xs = [0.0f32; 4];
        let mut ys = [0.0f32; 4];
        let mut zs = [0.0f32; 4];
        for lane in 0..4 {
            let (x, y, z) = match face {
                0 => (1.0, a[lane], b[lane]),
                1 => (-1.0, a[lane], b[lane]),
                2 => (a[lane], 1.0, b[lane]),
                3 => (a[lane], -1.0, b[lane]),
                4 => (a[lane], b[lane], 1.0),
                _ => (a[lane], b[lane], -1.0),
            };
            xs[lane] = x;
            ys[lane] = y;
            zs[lane] = z;
        }
        (xs, ys, zs)
    }

    /// Jittered SSAO-style UVs straddle a mip boundary between the quad rows.
    #[test]
    fn sample_2d_jittered_uvs_stay_simd_and_match_uniform_mip() {
        let tex = mipmapped_ramp(16);
        assert_eq!(tex.mip_count(), 5);
        let us = [0.3, 0.31, 0.3, 0.5];
        let vs = [0.3, 0.3, 0.32, 0.32];
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        let (w, h) = tex.base_dims();
        let lod = quad_lod_uniform(u, v, w, h);
        // The top row magnifies while the bottom row minifies, so the quad spans mips.
        assert!(lod > 1.0 && lod < 2.0, "lod = {lod}");
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::MirroredRepeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
        ];
        for state in states {
            let got = tex.sample_2d(&state, u, v);
            let want = tex.sample_2d_lod(&state, u, v, Lane4::splat_f32(lod));
            for ch in 0..4 {
                for lane in 0..4 {
                    let (a, b) = (got[ch].to_f32s()[lane], want[ch].to_f32s()[lane]);
                    assert!(
                        a.is_finite() && (0.0..=1.0).contains(&a),
                        "{state:?} {ch}/{lane}: {a}"
                    );
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "{state:?} {ch}/{lane}: {a} vs {b}"
                    );
                }
            }
        }
        // The old per-lane fallback mixes mip 0 (lane 0) with mips 1/2, so it must differ.
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let uniform = tex.sample_2d(&state, u, v);
        let per_lane = tex.sample_2d_lod(&state, u, v, quad_lod(u, v, w, h));
        let differs = (0..4).any(|lane| {
            (0..4).any(|ch| {
                uniform[ch].to_f32s()[lane].to_bits() != per_lane[ch].to_f32s()[lane].to_bits()
            })
        });
        assert!(
            differs,
            "sample_2d must use one uniform quad LOD, not per-lane LODs"
        );
    }

    /// A same-face quad must equal the per-lane reference on every face and mip mode.
    #[test]
    fn sample_cube_same_face_matches_scalar_reference() {
        let non_mip = textured_cube(8);
        let mip = mipmapped_cube(8);
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::None,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::None,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::MirroredRepeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::MirroredRepeat,
                wrap_t: WrapMode::MirroredRepeat,
                ..SamplerState::default()
            },
        ];
        for tex in [&non_mip, &mip] {
            for state in states {
                for face in 0..6 {
                    let (xs, ys, zs) = face_quad(face, -0.3, -0.2, 0.4, 0.4);
                    let got = tex.sample_cube(
                        &state,
                        Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
                        Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
                        Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
                    );
                    let want = cube_explicit_lod(tex, &state, xs, ys, zs);
                    for ch in 0..4 {
                        for lane in 0..4 {
                            let (a, b) = (got[ch].to_f32s()[lane], want[ch].to_f32s()[lane]);
                            assert_close(
                                a,
                                b,
                                FIXED_STEP,
                                &format!("{state:?} face {face} {ch}/{lane}"),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Negative control: a quad across the +X/+Y seam must still sample both faces.
    #[test]
    fn sample_cube_cross_face_seam_still_samples_both_faces() {
        let xs = [1.0, 0.2, 1.0, 0.3];
        let ys = [0.2, 1.0, 0.3, 1.0];
        let zs = [0.1, 0.1, 0.1, 0.1];
        let colors: [[u8; 4]; 6] = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [255, 0, 255, 255],
            [0, 255, 255, 255],
        ];
        let mut solid = Texture::new(TextureTarget::CubeMap);
        for (face, color) in colors.iter().enumerate() {
            solid
                .upload_2d(
                    face,
                    0,
                    1,
                    1,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(color),
                    UnpackParams::default(),
                )
                .expect("solid face");
        }
        let state = SamplerState::default();
        let out = solid.sample_cube(
            &state,
            Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
            Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
            Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
        );
        let lane = |l: usize| {
            [
                out[0].to_f32s()[l],
                out[1].to_f32s()[l],
                out[2].to_f32s()[l],
                out[3].to_f32s()[l],
            ]
        };
        assert_texel(lane(0), colors[0]);
        assert_texel(lane(1), colors[2]);
        assert_texel(lane(2), colors[0]);
        assert_texel(lane(3), colors[2]);

        // The per-lane fallback must also match the scalar reference on a mipmapped cube.
        let tex = mipmapped_cube(8);
        for mip_filter in [
            MipFilterMode::None,
            MipFilterMode::Nearest,
            MipFilterMode::Linear,
        ] {
            let state = SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            };
            let got = tex.sample_cube(
                &state,
                Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
                Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
                Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
            );
            let want = cube_explicit_lod(&tex, &state, xs, ys, zs);
            for ch in 0..4 {
                for l in 0..4 {
                    let (a, b) = (got[ch].to_f32s()[l], want[ch].to_f32s()[l]);
                    assert_close(a, b, FIXED_STEP, &format!("{state:?} {ch}/{l}"));
                }
            }
        }
    }

    /// Reads lane 0 of a quad color as `[r, g, b, a]`.
    fn lane0(out: [Lane4; 4]) -> [f32; 4] {
        [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ]
    }

    #[test]
    fn depth_and_float_format_decoding() {
        for gl in [0x1902u32, 0x81A5, 0x81A6, 0x8CAC] {
            assert_eq!(TexFormat::from_gl(gl), Some(TexFormat::Depth32F), "{gl:#x}");
        }
        assert_eq!(TexFormat::from_gl(0x88F0), Some(TexFormat::Depth24Stencil8));
        assert_eq!(TexFormat::from_gl(0x84F9), Some(TexFormat::Depth24Stencil8));
        assert_eq!(TexFormat::from_gl(0x8C41), Some(TexFormat::Srgb8));
        assert_eq!(TexFormat::from_gl(0x8C43), Some(TexFormat::Srgb8Alpha8));
        assert_eq!(TexFormat::from_gl(0x8815), Some(TexFormat::Rgba32F));
        assert_eq!(TexFormat::from_gl(0x881B), Some(TexFormat::Rgba16F));
        assert_eq!(TexFormat::from_gl(0x822D), Some(TexFormat::Rgba16F));
        assert_eq!(TexFormat::from_gl(0x822E), Some(TexFormat::Rgba32F));
        assert_eq!(TexFormat::from_gl(0x822F), Some(TexFormat::Rgba16F));
        assert_eq!(TexFormat::from_gl(0x8230), Some(TexFormat::Rgba32F));
        assert!(TexFormat::Depth32F.is_depth());
        assert!(TexFormat::Depth32F.is_float());
        assert!(!TexFormat::Rgba32F.is_depth());
        assert!(!TexFormat::Rgba8.is_float());
        assert_eq!(TexFormat::Depth32F.channels(), 1);

        // A `DEPTH_COMPONENT` float upload repeats depth across `rgb` and keeps alpha 1.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0.5f32.to_le_bytes());
        bytes.extend_from_slice(&0.25f32.to_le_bytes());
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            2,
            1,
            TexFormat::Depth32F,
            TexDataType::Float,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("depth upload");
        assert!(tex.is_float);
        let (_, _, rgba) = tex.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(rgba, vec![128, 128, 128, 255, 64, 64, 64, 255]);
    }

    #[test]
    fn upload_rgba32f_and_copy_level_roundtrip() {
        let rgba: Vec<f32> = (0..16).map(|i| i as f32 * 0.125).collect();
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_rgba32f(0, 0, 2, 2, &rgba).expect("float upload");
        assert_eq!(tex.level_is_float(0, 0), Some(true));
        assert_eq!(tex.level_bytes(0, 0), rgba.len() * 4);
        assert!(tex.has_level(0, 0));
        assert!(!tex.has_level(0, 1));

        let mut out = vec![0.0f32; 16];
        assert!(tex.copy_level_rgba32f(0, 0, &mut out));
        assert_eq!(out, rgba);

        // A short destination reports failure and leaves the caller's buffer untouched.
        let mut short = vec![-1.0f32; 15];
        assert!(!tex.copy_level_rgba32f(0, 0, &mut short));
        assert!(short.iter().all(|v| *v == -1.0));
        assert!(!tex.copy_level_rgba32f(0, 1, &mut out));
        assert!(!tex.copy_level_rgba8(0, 1, &mut [0u8; 16]));

        // A short source is rejected before any level is installed.
        assert_eq!(
            tex.upload_rgba32f(0, 1, 2, 2, &rgba[..15]),
            Err("upload_rgba32f source too short")
        );
        assert!(!tex.has_level(0, 1));

        let mut bytes = vec![0u8; 16];
        assert!(tex.copy_level_rgba8(0, 0, &mut bytes));
        assert_eq!(&bytes[..8], &[0, 32, 64, 96, 128, 159, 191, 223]);
    }

    #[test]
    fn upload_depth_f32_roundtrip_and_reads_depth_in_rgb() {
        let depth = [0.25f32, 0.5, 0.75, 1.0];
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_depth_f32(0, 0, 2, 2, &depth)
            .expect("depth upload");
        assert_eq!(tex.level_is_float(0, 0), Some(true));
        assert!(tex.is_float);
        // Depth packs one f32 per texel, so this 2x2 level is 16 bytes, not 64.
        assert_eq!(tex.level_bytes(0, 0), 4 * 4);

        let mut out = vec![0.0f32; 4];
        assert!(tex.copy_level_depth_f32(0, 0, &mut out));
        assert_eq!(out, depth);
        assert!(!tex.copy_level_depth_f32(0, 0, &mut out[..3]));
        assert!(!tex.copy_level_depth_f32(0, 1, &mut out));

        // Depth is stored as `[d, d, d, 1]`, so both `.r` and `.rgb` read the depth.
        let mut rgba = vec![0.0f32; 16];
        assert!(tex.copy_level_rgba32f(0, 0, &mut rgba));
        assert_eq!(&rgba[..4], &[0.25, 0.25, 0.25, 1.0]);

        let state = nearest_state(WrapMode::ClampToEdge);
        let c = sample_2d_at(&tex, &state, 0.25, 0.25);
        assert_eq!(c, [0.25, 0.25, 0.25, 1.0]);
        let c = sample_2d_at(&tex, &state, 0.75, 0.25);
        assert_eq!(c, [0.5, 0.5, 0.5, 1.0]);

        assert_eq!(
            tex.upload_depth_f32(0, 1, 2, 2, &depth[..3]),
            Err("upload_depth_f32 source too short")
        );
        assert!(!tex.has_level(0, 1));
    }

    /// A top-down plane whose texel `(row, col)` is distinct per row and channel.
    fn plane_rgba8(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        for row in 0..height {
            for col in 0..width {
                let v = (row * 16 + col) as u8;
                bytes.extend_from_slice(&[v, v.wrapping_add(1), v.wrapping_add(2), 255]);
            }
        }
        bytes
    }

    /// A top-down RGBA32F plane whose texel `(row, col)` is distinct per row and channel.
    fn plane_rgba32f(width: u32, height: u32) -> Vec<f32> {
        let mut floats = Vec::new();
        for row in 0..height {
            for col in 0..width {
                let v = (row * 8 + col) as f32;
                floats.extend_from_slice(&[v, v + 0.125, v + 0.25, v + 0.375]);
            }
        }
        floats
    }

    #[test]
    fn flipped_rgba8_upload_and_copy_round_trip_rows() {
        let (w, h) = (3u32, 4u32);
        let plane = plane_rgba8(w, h);
        let row = (w * 4) as usize;
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d_flipped(0, 0, w, h, &plane);

        // Texture row 0 is the plane's last row, and the last texture row the plane's first.
        let mut level = vec![0u8; plane.len()];
        assert!(tex.copy_level_rgba8(0, 0, &mut level));
        assert_eq!(&level[..row], &plane[3 * row..4 * row]);
        assert_eq!(&level[3 * row..4 * row], &plane[..row]);

        // Copying back out in plane order restores the uploaded plane.
        let mut back = vec![0u8; plane.len()];
        assert!(tex.copy_level_rgba8_flipped(0, 0, &mut back));
        assert_eq!(back, plane);

        // A short or missing destination fails and stays untouched.
        let mut short = vec![7u8; plane.len() - 1];
        assert!(!tex.copy_level_rgba8_flipped(0, 0, &mut short));
        assert!(short.iter().all(|b| *b == 7));
        assert!(!tex.copy_level_rgba8_flipped(0, 1, &mut back));

        // Negative control: an unflipped upload stores the plane as-is, so reading it back
        // in plane order reverses the rows.
        let mut plain = Texture::new(TextureTarget::Tex2D);
        plain
            .upload_2d(
                0,
                0,
                w,
                h,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&plane),
                UnpackParams::default(),
            )
            .expect("plain upload");
        let mut unflipped = vec![0u8; plane.len()];
        assert!(plain.copy_level_rgba8_flipped(0, 0, &mut unflipped));
        assert_eq!(&unflipped[..row], &plane[3 * row..4 * row]);
        assert_ne!(unflipped, plane);

        // Out-of-range face and level are ignored instead of panicking.
        tex.upload_2d_flipped(1, 0, w, h, &plane);
        tex.upload_2d_flipped(0, 40, w, h, &plane);
        assert_eq!(tex.mip_count(), 1);
    }

    #[test]
    fn flipped_rgba32f_upload_and_copy_round_trip_rows() {
        let (w, h) = (2u32, 3u32);
        let plane = plane_rgba32f(w, h);
        let row = (w * 4) as usize;
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_rgba32f_flipped(0, 0, w, h, &plane);

        let mut level = vec![0.0f32; plane.len()];
        assert!(tex.copy_level_rgba32f(0, 0, &mut level));
        assert_eq!(&level[..row], &plane[2 * row..3 * row]);
        assert_eq!(&level[2 * row..3 * row], &plane[..row]);

        let mut back = vec![0.0f32; plane.len()];
        assert!(tex.copy_level_rgba32f_flipped(0, 0, &mut back));
        assert_eq!(back, plane);

        let mut short = vec![-1.0f32; plane.len() - 1];
        assert!(!tex.copy_level_rgba32f_flipped(0, 0, &mut short));
        assert!(short.iter().all(|v| *v == -1.0));

        // Out-of-range level and a short source are ignored instead of panicking.
        tex.upload_rgba32f_flipped(0, 40, w, h, &plane);
        tex.upload_rgba32f_flipped(0, 1, w, h, &plane[..plane.len() - 1]);
        assert_eq!(tex.mip_count(), 1);
    }

    /// Flipped RGBA16F copy decodes every half bit pattern bit-exactly through the SIMD path.
    #[test]
    fn flipped_rgba16f_copy_decodes_every_half_pattern() {
        let (w, h) = (128u32, 128u32);
        let half: Vec<u16> = (0..=0xffffu32).map(|v| v as u16).collect();
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.faces[0].push(MipLevel {
            width: w,
            height: h,
            depth: 1,
            format: TexFormat::Rgba16F,
            data: TexelData::F16(half),
        });
        let mut out = vec![0.0f32; (w * h * 4) as usize];
        assert!(tex.copy_level_rgba32f_flipped(0, 0, &mut out));
        for row in 0..h as usize {
            for col in 0..w as usize {
                let src_texel = (h as usize - 1 - row) * w as usize + col;
                let dst_texel = row * w as usize + col;
                for ch in 0..4 {
                    let pattern = (src_texel * 4 + ch) as u16;
                    let want = f16_to_f32(pattern);
                    assert_eq!(
                        out[dst_texel * 4 + ch].to_bits(),
                        want.to_bits(),
                        "row {row} col {col} ch {ch} half {pattern:#06x}"
                    );
                }
            }
        }
    }

    #[test]
    fn flipped_depth_upload_and_copy_round_trip_rows() {
        let (w, h) = (3u32, 2u32);
        let plane: Vec<f32> = (0..(w * h)).map(|i| i as f32 * 0.125).collect();
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_depth_f32_flipped(0, 0, w, h, &plane);

        let mut level = vec![0.0f32; plane.len()];
        assert!(tex.copy_level_depth_f32(0, 0, &mut level));
        assert_eq!(&level[..3], &plane[3..6]);
        assert_eq!(&level[3..6], &plane[..3]);

        let mut back = vec![0.0f32; plane.len()];
        assert!(tex.copy_level_depth_f32_flipped(0, 0, &mut back));
        assert_eq!(back, plane);

        // The flipped depth upload still stores `[d, d, d, 1]` in texture row order.
        let mut rgba = vec![0.0f32; (w * h * 4) as usize];
        assert!(tex.copy_level_rgba32f(0, 0, &mut rgba));
        assert_eq!(&rgba[..4], &[0.375, 0.375, 0.375, 1.0]);

        assert!(!tex.copy_level_depth_f32_flipped(0, 0, &mut back[..3]));
        tex.upload_depth_f32_flipped(0, 40, w, h, &plane);
        tex.upload_depth_f32_flipped(0, 1, w, h, &plane[..plane.len() - 1]);
        assert_eq!(tex.mip_count(), 1);
    }

    #[test]
    fn flipped_uploads_reuse_existing_level_buffers_on_repeated_frames() {
        let (w, h) = (4u32, 3u32);
        let first8 = plane_rgba8(w, h);
        let second8: Vec<u8> = first8.iter().map(|v| v.wrapping_add(17)).collect();

        let mut rgba8 = Texture::new(TextureTarget::Tex2D);
        rgba8.upload_2d_flipped(0, 0, w, h, &first8);
        let TexelData::U8(d0) = &rgba8.faces[0][0].data else {
            panic!("expected U8")
        };
        let ptr8 = d0.as_ptr() as usize;
        rgba8.upload_2d_flipped(0, 0, w, h, &second8);
        let TexelData::U8(d1) = &rgba8.faces[0][0].data else {
            panic!("expected U8")
        };
        assert_eq!(d1.as_ptr() as usize, ptr8, "rgba8 buffer reused");
        assert_eq!(rgba8.level_format(0, 0), Some(TexFormat::Rgba8));
        assert!(!rgba8.is_float);
        let mut back8 = vec![0u8; second8.len()];
        assert!(rgba8.copy_level_rgba8_flipped(0, 0, &mut back8));
        assert_eq!(back8, second8);

        let mut srgb = Texture::new(TextureTarget::Tex2D);
        srgb.upload_2d(
            0,
            0,
            w,
            h,
            TexFormat::Srgb8Alpha8,
            TexDataType::UnsignedByte,
            Some(&first8),
            UnpackParams::default(),
        )
        .expect("srgb upload");
        let TexelData::U8(s0) = &srgb.faces[0][0].data else {
            panic!("expected U8")
        };
        let sptr = s0.as_ptr() as usize;
        srgb.upload_2d_flipped(0, 0, w, h, &second8);
        let TexelData::U8(s1) = &srgb.faces[0][0].data else {
            panic!("expected U8")
        };
        assert_eq!(s1.as_ptr() as usize, sptr, "srgb buffer reused");
        assert_eq!(srgb.level_format(0, 0), Some(TexFormat::Srgb8Alpha8));

        let firstf = plane_rgba32f(w, h);
        let secondf: Vec<f32> = firstf.iter().map(|v| v + 3.0).collect();
        let mut rgba32 = Texture::new(TextureTarget::Tex2D);
        rgba32.upload_rgba32f_flipped(0, 0, w, h, &firstf);
        let TexelData::F32(f0) = &rgba32.faces[0][0].data else {
            panic!("expected F32")
        };
        let ptrf = f0.as_ptr() as usize;
        rgba32.upload_rgba32f_flipped(0, 0, w, h, &secondf);
        let TexelData::F32(f1) = &rgba32.faces[0][0].data else {
            panic!("expected F32")
        };
        assert_eq!(f1.as_ptr() as usize, ptrf, "rgba32f buffer reused");
        assert_eq!(rgba32.level_format(0, 0), Some(TexFormat::Rgba32F));
        assert!(rgba32.is_float);
        let mut backf = vec![0.0f32; secondf.len()];
        assert!(rgba32.copy_level_rgba32f_flipped(0, 0, &mut backf));
        assert_eq!(backf, secondf);

        let mut rgba16 = Texture::new(TextureTarget::Tex2D);
        rgba16.upload_rgba16f_flipped(0, 0, w, h, &firstf);
        let TexelData::F16(h0) = &rgba16.faces[0][0].data else {
            panic!("expected F16")
        };
        let ptrh = h0.as_ptr() as usize;
        rgba16.upload_rgba16f_flipped(0, 0, w, h, &secondf);
        let TexelData::F16(h1) = &rgba16.faces[0][0].data else {
            panic!("expected F16")
        };
        assert_eq!(h1.as_ptr() as usize, ptrh, "rgba16f buffer reused");
        assert_eq!(rgba16.level_format(0, 0), Some(TexFormat::Rgba16F));
        assert!(rgba16.is_float);
        let want_half: Vec<u16> = (0..h)
            .rev()
            .flat_map(|row| {
                let src = (row * w * 4) as usize;
                secondf[src..src + (w * 4) as usize]
                    .iter()
                    .map(|v| f32_to_f16(*v))
            })
            .collect();
        assert_eq!(h1.as_slice(), want_half.as_slice());
        let mut back16 = vec![0.0f32; secondf.len()];
        assert!(rgba16.copy_level_rgba32f_flipped(0, 0, &mut back16));
        assert_eq!(back16, secondf);

        let firstd: Vec<f32> = (0..(w * h)).map(|i| i as f32 * 0.125).collect();
        let secondd: Vec<f32> = firstd.iter().map(|v| v + 1.5).collect();
        let mut depth = Texture::new(TextureTarget::Tex2D);
        depth.upload_depth_f32_flipped(0, 0, w, h, &firstd);
        let TexelData::Depth(d0) = &depth.faces[0][0].data else {
            panic!("expected Depth")
        };
        let ptrd = d0.as_ptr() as usize;
        depth.upload_depth_f32_flipped(0, 0, w, h, &secondd);
        let TexelData::Depth(d1) = &depth.faces[0][0].data else {
            panic!("expected Depth")
        };
        assert_eq!(d1.as_ptr() as usize, ptrd, "depth buffer reused");
        assert_eq!(depth.level_format(0, 0), Some(TexFormat::Depth32F));
        assert!(depth.is_float);
        let mut backd = vec![0.0f32; secondd.len()];
        assert!(depth.copy_level_depth_f32_flipped(0, 0, &mut backd));
        assert_eq!(backd, secondd);

        // Negative control: a new size replaces the level instead of reusing its buffer.
        rgba16.upload_rgba16f_flipped(0, 0, 3, 2, &[1.0f32; 3 * 2 * 4]);
        assert_eq!(rgba16.level_dims(0, 0), Some((3, 2)));
        assert_eq!(rgba16.level_bytes(0, 0), 3 * 2 * 4 * 2);
    }

    #[test]
    fn unpack_row_length_skip_pixels_and_skip_rows() {
        // A 4-wide source holding a 2x2 patch at (1, 1), with `row_length = 4`.
        let mut source = Vec::new();
        for i in 0..12u8 {
            source.extend_from_slice(&[i, i, i, 255]);
        }
        let unpack = UnpackParams {
            row_length: 4,
            skip_pixels: 1,
            skip_rows: 1,
            ..UnpackParams::default()
        };
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&source),
            unpack,
        )
        .expect("skewed upload");
        let (_, _, data) = tex.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(
            data,
            vec![5, 5, 5, 255, 6, 6, 6, 255, 9, 9, 9, 255, 10, 10, 10, 255]
        );

        // Negative control: without the skew the same source yields the top-left patch.
        let mut plain = Texture::new(TextureTarget::Tex2D);
        plain
            .upload_2d(
                0,
                0,
                2,
                2,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&source),
                UnpackParams {
                    alignment: 1,
                    ..UnpackParams::default()
                },
            )
            .expect("plain upload");
        let (_, _, data) = plain.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(&data[..4], &[0, 0, 0, 255]);
        assert_eq!(&data[12..16], &[3, 3, 3, 255]);

        // `sub_image_2d` honors the same skew when it replaces a sub-rectangle.
        let mut sub = upload_rgba8(4, 4, &[0u8; 64]);
        sub.sub_image_2d(
            0,
            0,
            1,
            1,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            &source,
            unpack,
        )
        .expect("skewed sub image");
        let (_, _, data) = sub.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(&data[20..24], &[5, 5, 5, 255]);
        assert_eq!(&data[24..28], &[6, 6, 6, 255]);
        assert_eq!(&data[36..40], &[9, 9, 9, 255]);
        assert_eq!(&data[40..44], &[10, 10, 10, 255]);
    }

    #[test]
    fn sub_image_2d_out_of_bounds_returns_error_and_keeps_texels() {
        let mut tex = upload_rgba8(4, 4, &[7u8; 64]);
        let before = tex.copy_rgba8(0, 0).expect("level 0").2;
        let patch = [255u8; 8];
        for (x, y, w, h) in [(3, 0, 2, 1), (0, 3, 1, 2), (4, 0, 1, 1), (1, 1, 4096, 1)] {
            let got = tex.sub_image_2d(
                0,
                0,
                x,
                y,
                w,
                h,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                &patch,
                UnpackParams::default(),
            );
            assert_eq!(got, Err("sub_image_2d out of bounds"), "({x}, {y}) {w}x{h}");
            assert_eq!(tex.copy_rgba8(0, 0).expect("level 0").2, before);
        }

        // Negative control: the last fully in-bounds rectangle still writes.
        tex.sub_image_2d(
            0,
            0,
            2,
            2,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            &[255u8; 16],
            UnpackParams::default(),
        )
        .expect("in bounds");
        let (_, _, data) = tex.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(&data[40..44], &[255, 255, 255, 255]);
        assert_eq!(&data[60..64], &[255, 255, 255, 255]);
        assert_eq!(&data[0..4], &[7, 7, 7, 7]);
    }

    #[test]
    fn is_complete_checks_mips_cube_faces_and_webgl1_npot_rules() {
        let mut tex = upload_rgba8(4, 4, &[255u8; 64]);
        assert!(tex.is_complete(false));
        assert!(tex.is_complete(true));

        // A mip filter without a chain is incomplete until every level exists.
        tex.sampler.mip_filter = MipFilterMode::Nearest;
        assert!(
            !tex.is_complete(true),
            "a missing mip chain must be incomplete"
        );
        tex.generate_mipmaps();
        assert!(tex.is_complete(true));
        assert!(tex.is_complete(false));

        // WebGL 1 rejects NPOT repeat, and accepts it once both axes clamp.
        let mut npot = upload_rgba8(3, 3, &[255u8; 36]);
        assert!(
            !npot.is_complete(false),
            "NPOT repeat must be incomplete in WebGL 1"
        );
        assert!(npot.is_complete(true));
        npot.sampler.wrap_s = WrapMode::ClampToEdge;
        assert!(
            !npot.is_complete(false),
            "one repeating NPOT axis must stay incomplete"
        );
        npot.sampler.wrap_t = WrapMode::ClampToEdge;
        assert!(npot.is_complete(false));
        npot.sampler.mip_filter = MipFilterMode::Linear;
        assert!(
            !npot.is_complete(false),
            "NPOT with a mip filter must stay incomplete"
        );

        // A cube map needs all six faces, matching sizes and a square base.
        let mut cube = Texture::new(TextureTarget::CubeMap);
        for face in 0..5 {
            cube.upload_2d(
                face,
                0,
                2,
                2,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[255u8; 16]),
                UnpackParams::default(),
            )
            .expect("face");
        }
        assert!(
            !cube.is_complete(true),
            "a missing cube face must be incomplete"
        );
        cube.upload_2d(
            5,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255u8; 16]),
            UnpackParams::default(),
        )
        .expect("face 5");
        assert!(cube.is_complete(true));
        cube.upload_2d(
            5,
            0,
            2,
            4,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255u8; 32]),
            UnpackParams::default(),
        )
        .expect("face 5 resize");
        assert!(
            !cube.is_complete(true),
            "mismatched cube faces must be incomplete"
        );

        let mut tall = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            tall.upload_2d(
                face,
                0,
                2,
                4,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[255u8; 32]),
                UnpackParams::default(),
            )
            .expect("tall face");
        }
        assert!(
            !tall.is_complete(true),
            "a non-square cube face must be incomplete"
        );
    }

    #[test]
    fn tex_image_at_level_one_leaves_an_empty_level_zero() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            1,
            32,
            32,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            None,
            UnpackParams::default(),
        )
        .expect("level 1 upload");
        // Level 0 stays a reserved `0x0` slot: no invented dimensions, no texel bytes.
        assert_eq!(tex.mip_count(), 2, "the level 0 slot must exist");
        assert_eq!(tex.base_dims(), (0, 0), "level 0 must not be invented");
        assert_eq!(tex.level_bytes(0, 0), 0, "level 0 must hold no pixels");
        assert_eq!(tex.level_bytes(0, 1), 32 * 32 * 4);
        assert_eq!(
            tex.byte_size(),
            32 * 32 * 4,
            "only the uploaded level is priced"
        );
        assert!(!tex.is_complete(true), "a 0x0 base level is incomplete");
        assert!(!tex.is_complete(false), "a 0x0 base level is incomplete");
        // Sampling the incomplete chain is the GL clear value, never a panic or a divide.
        let u = Lane4::splat_f32(0.25);
        let v = Lane4::splat_f32(0.25);
        for mip_filter in [MipFilterMode::None, MipFilterMode::Linear] {
            let state = SamplerState {
                mip_filter,
                ..SamplerState::default()
            };
            let black = tex.sample_2d(&state, u, v);
            assert_eq!(black[3].to_f32s(), [1.0; 4], "alpha stays opaque");
            assert_eq!(black[0].to_f32s(), [0.0; 4], "red stays black");
        }
        // `generate_mipmaps` cannot derive a chain from a `0x0` base and leaves it alone.
        tex.generate_mipmaps();
        assert_eq!(tex.byte_size(), 32 * 32 * 4);
        // Negative control: a real level 0 keeps its texels when a mip is uploaded above it.
        let mut full = upload_rgba8(32, 32, &[7u8; 32 * 32 * 4]);
        full.upload_2d(
            0,
            1,
            16,
            16,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            None,
            UnpackParams::default(),
        )
        .expect("mip upload");
        assert_eq!(full.base_dims(), (32, 32));
        assert_eq!(full.byte_size(), 32 * 32 * 4 + 16 * 16 * 4);
    }

    #[test]
    fn texture_max_level_caps_the_required_mip_chain() {
        let mut tex = gradient(4, 4);
        tex.sampler.mip_filter = MipFilterMode::Linear;
        // A 4x4 base needs levels 0..=2 without a cap.
        assert!(
            !tex.is_complete(true),
            "a missing mip chain must be incomplete"
        );
        tex.generate_mipmaps();
        assert!(tex.is_complete(true));
        assert_eq!(tex.mip_count(), 3);

        // `TEXTURE_MAX_LEVEL` caps the chain at `q`, so the levels below the cap suffice.
        tex.faces[0].truncate(2);
        assert!(!tex.is_complete(true), "q = 2 still needs level 2");
        tex.sampler.max_level = 1;
        assert!(tex.is_complete(true), "q = 1 needs levels 0 and 1 only");
        // Negative control: a cap cannot invent the level it names.
        tex.faces[0].truncate(1);
        assert!(!tex.is_complete(true), "q = 1 still needs level 1");
        tex.sampler.max_level = 0;
        assert!(tex.is_complete(true), "q = 0 needs the base level only");
        // A cap past `p` changes nothing: the chain ends at the 1x1 level.
        tex.generate_mipmaps();
        tex.sampler.max_level = 1000;
        assert!(tex.is_complete(true));
    }

    #[test]
    fn immutable_storage_completes_a_short_mip_chain() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.allocate_storage(2, 4, 4, false).expect("storage");
        tex.sampler.mip_filter = MipFilterMode::Linear;
        assert_eq!(tex.mip_count(), 2);
        assert!(
            tex.is_complete(true),
            "texStorage2D(levels = 2) needs levels 0 and 1"
        );

        // Negative control: the same two levels uploaded mutably still need the 1x1 level.
        let mut mutable = Texture::new(TextureTarget::Tex2D);
        for (level, size) in [(0usize, 4u32), (1, 2)] {
            let bytes = vec![0u8; (size * size * 4) as usize];
            mutable
                .upload_2d(
                    0,
                    level,
                    size,
                    size,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    UnpackParams::default(),
                )
                .expect("upload");
        }
        mutable.sampler.mip_filter = MipFilterMode::Linear;
        assert!(
            !mutable.is_complete(true),
            "a mutable 4x4 needs level 2 as well"
        );

        // A single immutable level is complete with a mip filter, since `p = 0`.
        let mut one = Texture::new(TextureTarget::Tex2D);
        one.allocate_storage(1, 4, 4, false).expect("storage");
        one.sampler.mip_filter = MipFilterMode::Linear;
        assert!(one.is_complete(true));

        // An immutable cube map needs every face at the levels it allocated.
        let mut cube = Texture::new(TextureTarget::CubeMap);
        cube.allocate_storage(2, 2, 2, false).expect("cube storage");
        cube.sampler.mip_filter = MipFilterMode::Linear;
        assert!(cube.is_complete(true));
        cube.faces[3].truncate(1);
        assert!(
            !cube.is_complete(true),
            "a truncated immutable face is incomplete"
        );
    }

    #[test]
    fn is_complete_with_sampler_judges_the_passed_state() {
        let mut tex = gradient(4, 4);
        tex.sampler.mip_filter = MipFilterMode::Linear;
        tex.generate_mipmaps();
        let mip = SamplerState {
            mip_filter: MipFilterMode::Linear,
            ..SamplerState::default()
        };
        let linear = SamplerState {
            mip_filter: MipFilterMode::None,
            ..SamplerState::default()
        };
        assert!(tex.is_complete_with_sampler(&mip, true));
        assert!(tex.is_complete_with_sampler(&linear, true));

        // The texture's own sampler says "no mips"; a mipmapped sampler object must not
        // inherit that answer, and vice versa.
        let single = gradient(4, 4);
        assert!(single.is_complete(true));
        assert!(!single.is_complete_with_sampler(&mip, true));
        assert!(single.is_complete_with_sampler(&linear, true));

        // `base_level` moves both the base image and the required chain.
        let base1 = SamplerState {
            base_level: 1,
            mip_filter: MipFilterMode::Linear,
            ..SamplerState::default()
        };
        assert!(
            tex.is_complete_with_sampler(&base1, true),
            "levels 1 and 2 form the chain"
        );

        // The WebGL 1 NPOT rule reads the passed state too.
        let mut npot = gradient(3, 3);
        npot.sampler.wrap_s = WrapMode::ClampToEdge;
        npot.sampler.wrap_t = WrapMode::ClampToEdge;
        assert!(npot.is_complete(false));
        assert!(!npot.is_complete_with_sampler(&SamplerState::default(), false));
    }

    #[test]
    fn is_cube_complete_requires_matching_square_level_zero_faces() {
        let mut cube = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            cube.upload_2d(
                face,
                0,
                2,
                2,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[face as u8; 16]),
                UnpackParams::default(),
            )
            .expect("face");
        }
        assert!(cube.is_cube_complete());

        // A 2D texture is never cube complete, and neither is an empty cube map.
        assert!(!gradient(2, 2).is_cube_complete());
        assert!(!Texture::new(TextureTarget::CubeMap).is_cube_complete());

        // Every face is required.
        let mut missing = Texture::new(TextureTarget::CubeMap);
        for face in 0..5 {
            missing
                .upload_2d(
                    face,
                    0,
                    2,
                    2,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&[255u8; 16]),
                    UnpackParams::default(),
                )
                .expect("face");
        }
        assert!(
            !missing.is_cube_complete(),
            "a missing cube face is not cube complete"
        );

        // Faces must be square and match in dimensions.
        let mut tall = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            tall.upload_2d(
                face,
                0,
                2,
                4,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[255u8; 32]),
                UnpackParams::default(),
            )
            .expect("tall face");
        }
        assert!(
            !tall.is_cube_complete(),
            "a non-square face is not cube complete"
        );

        // Faces must also match in format, even at equal dimensions.
        let mut mixed = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            mixed
                .upload_2d(
                    face,
                    0,
                    2,
                    2,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&[255u8; 16]),
                    UnpackParams::default(),
                )
                .expect("face");
        }
        assert!(mixed.is_cube_complete());
        mixed
            .upload_rgba32f(5, 0, 2, 2, &[0.0; 16])
            .expect("float face");
        assert!(
            !mixed.is_cube_complete(),
            "a float face mixed with U8 is not cube complete"
        );
    }

    #[test]
    fn sampler_level_window_and_lod_clamps_select_levels() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        solid_level(&mut tex, 0, 4, 4, [255, 0, 0, 255]);
        solid_level(&mut tex, 1, 2, 2, [0, 255, 0, 255]);
        solid_level(&mut tex, 2, 1, 1, [0, 0, 255, 255]);
        let state = SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let uv = (Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));

        // `max_level` caps the chain, so a far LOD lands on mip 1.
        let capped = SamplerState {
            max_level: 1,
            ..state
        };
        let out = tex.sample_2d_lod(&capped, uv.0, uv.1, Lane4::splat_f32(4.0));
        assert_texel(lane0(out), [0, 255, 0, 255]);

        // `base_level` moves the mag level to mip 2.
        let high = SamplerState {
            base_level: 2,
            ..state
        };
        let out = tex.sample_2d_lod(&high, uv.0, uv.1, Lane4::zero());
        assert_texel(lane0(out), [0, 0, 255, 255]);

        // `min_lod` forces mip 2 even for a quad that would magnify at LOD 0.
        let forced = SamplerState {
            min_lod: 2.0,
            ..state
        };
        let u = Lane4::from_f32s(0.125, 0.375, 0.125, 0.375);
        let v = Lane4::from_f32s(0.125, 0.125, 0.375, 0.375);
        assert_texel(lane0(tex.sample_2d(&forced, u, v)), [0, 0, 255, 255]);

        // `max_lod` keeps a far LOD on mip 0.
        let near = SamplerState {
            max_lod: 0.0,
            ..state
        };
        let out = tex.sample_2d_lod(&near, uv.0, uv.1, Lane4::splat_f32(3.0));
        assert_texel(lane0(out), [255, 0, 0, 255]);

        // Negative control: the default window still reaches the last level.
        let out = tex.sample_2d_lod(&state, uv.0, uv.1, Lane4::splat_f32(3.0));
        assert_texel(lane0(out), [0, 0, 255, 255]);
    }

    #[test]
    fn byte_estimates_match_allocated_storage() {
        assert_eq!(Texture::estimate_upload_bytes(4, 4, false), 64);
        assert_eq!(Texture::estimate_upload_bytes(4, 4, true), 256);
        assert_eq!(Texture::estimate_upload_bytes(0, 4, true), 0);

        let tex = gradient(4, 4);
        assert_eq!(tex.level_bytes(0, 0), 64);
        assert_eq!(tex.level_bytes(0, 1), 0);
        assert_eq!(tex.level_bytes(1, 0), 0);
        assert_eq!(tex.level_is_float(0, 0), Some(false));
        assert_eq!(tex.level_is_float(0, 1), None);
        // The chain below a 4x4 RGBA8 base is 2x2 plus 1x1.
        assert_eq!(tex.estimate_mipmap_delta_bytes(), 16 + 4);

        let mut float = Texture::new(TextureTarget::Tex2D);
        float
            .upload_rgba32f(0, 0, 4, 4, &[0.0; 64])
            .expect("float upload");
        assert_eq!(float.estimate_mipmap_delta_bytes(), 64 + 16);
        assert_eq!(float.level_bytes(0, 0), 256);
        assert_eq!(
            Texture::new(TextureTarget::Tex2D).estimate_mipmap_delta_bytes(),
            0
        );
    }

    /// The 4-quad POT nearest kernel must match the general nearest sampler bit for bit.
    /// A linear POT `SamplerState` with the given wraps and no mip filtering.
    fn linear_pot_state(wrap_s: WrapMode, wrap_t: WrapMode) -> SamplerState {
        SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s,
            wrap_t,
            ..SamplerState::default()
        }
    }

    /// A resolved unit must reproduce `sample_2d_16_bound` bit for bit for `REPEAT`,
    /// `CLAMP_TO_EDGE` and their cross product, including the inactive-quad contract.
    #[test]
    fn fast_2d_unit_sample_matches_bound_sample() {
        let wraps = [WrapMode::Repeat, WrapMode::ClampToEdge];
        let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
        let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
        let v = Lane16::from_array(core::array::from_fn(|i| coords[(i * 3 + 1) % coords.len()]));
        let actives = [
            Lane16::splat_f32(1.0),
            Lane16::from_array(core::array::from_fn(|i| if i / 4 == 1 { 0.0 } else { 1.0 })),
            Lane16::from_array(core::array::from_fn(|i| {
                if i < 4 || i >= 12 {
                    0.0
                } else {
                    1.0
                }
            })),
        ];
        for &(w, h) in &[(4u32, 4u32), (8, 2), (2, 8), (16, 16)] {
            let tex = gradient(w, h);
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let state = linear_pot_state(wrap_s, wrap_t);
                    let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
                    for active in &actives {
                        let mut want = [Lane16::splat_f32(9.0); 4];
                        sample_2d_16_bound(&tex, &state, &u, &v, active, &mut want);
                        let mut got = [Lane16::splat_f32(9.0); 4];
                        unit.sample_into(&u, &v, active, &mut got);
                        for c in 0..4 {
                            for q in 0..4 {
                                assert_eq!(
                                    got[c].0[q].to_bits(),
                                    want[c].0[q].to_bits(),
                                    "{w}x{h} {wrap_s:?} {wrap_t:?} c{c} q{q}"
                                );
                            }
                        }
                    }
                }
            }
        }

        // Negative control: `REPEAT` and `CLAMP_TO_EDGE` must still disagree off the edge.
        let tex = gradient(4, 4);
        let out_of_range = (Lane16::splat_f32(1.25), Lane16::splat_f32(0.5));
        let all = Lane16::splat_f32(1.0);
        let mut repeat = [Lane16::zero(); 4];
        let mut clamp = [Lane16::zero(); 4];
        resolve_fast_2d(&tex, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat))
            .expect("repeat unit")
            .sample_into(&out_of_range.0, &out_of_range.1, &all, &mut repeat);
        resolve_fast_2d(
            &tex,
            &linear_pot_state(WrapMode::ClampToEdge, WrapMode::ClampToEdge),
        )
        .expect("clamp unit")
        .sample_into(&out_of_range.0, &out_of_range.1, &all, &mut clamp);
        assert_ne!(
            repeat[0].0[0].to_bits(),
            clamp[0].0[0].to_bits(),
            "the wrap rule must still reach the kernel"
        );
    }

    /// The integer packed round matches the float pack bit for bit on every bilerp output.
    #[test]
    fn packed_bilerp_round_matches_float_pack_for_all_outputs() {
        let int_pack = |i: i32| -> u8 {
            let t = i + 32768;
            let mut q = t >> 16;
            if (t & 0xffff) == 0xffff && q >= 129 {
                q += 1;
            }
            q as u8
        };
        for i in 0..=255 * 65536 {
            let v = i as f32 * INV_255_65536;
            let want = (v * 255.0 + 0.5) as u8;
            assert_eq!(int_pack(i), want, "fixed-point value {i}");
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            assert_eq!(round_bilerp_channel_i32(i), want, "fixed-point value {i}");
        }
    }

    /// Packed RGBA8 sampling must match `sample_into` plus `pack_rgba8_quad` bit for bit.
    #[test]
    fn fast_2d_unit_packed_matches_sample_into_and_pack() {
        let wraps = [WrapMode::Repeat, WrapMode::ClampToEdge];
        let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
        let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
        let v = Lane16::from_array(core::array::from_fn(|i| coords[(i * 3 + 1) % coords.len()]));
        for &(w, h) in &[(1u32, 1u32), (2, 2), (4, 4), (8, 2), (2, 8), (16, 16)] {
            let tex = gradient(w, h);
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let state = linear_pot_state(wrap_s, wrap_t);
                    let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
                    for qm in [0xFu8, 0b0101, 0b1010, 0b0001] {
                        let active = Lane16(core::array::from_fn(|q| {
                            if qm & (1 << q) != 0 {
                                Lane4::all_ones()
                            } else {
                                Lane4::zero()
                            }
                        }));
                        for alpha_byte in [0u8, 0xFF] {
                            let mut sampled = [Lane16::splat_f32(7.0); 4];
                            unit.sample_into(&u, &v, &active, &mut sampled);
                            let mut want = [[0u8; 4]; 16];
                            for q in 0..4 {
                                let [p0, p1, p2, p3] = Lane4::pack_rgba8_quad(
                                    sampled[0].0[q],
                                    sampled[1].0[q],
                                    sampled[2].0[q],
                                    sampled[3].0[q],
                                );
                                let base = q * 4;
                                want[base] = [p0[0], p0[1], p0[2], p0[3] | alpha_byte];
                                want[base + 1] = [p1[0], p1[1], p1[2], p1[3] | alpha_byte];
                                want[base + 2] = [p2[0], p2[1], p2[2], p2[3] | alpha_byte];
                                want[base + 3] = [p3[0], p3[1], p3[2], p3[3] | alpha_byte];
                            }
                            let mut got = [[9u8; 4]; 16];
                            let ok = unit.sample_u8_packed_4quads(&u, &v, qm, alpha_byte, &mut got);
                            assert!(
                                ok,
                                "{w}x{h} {wrap_s:?} {wrap_t:?} qm {qm:#x} alpha {alpha_byte:#x}"
                            );
                            assert_eq!(
                                got, want,
                                "{w}x{h} {wrap_s:?} {wrap_t:?} qm {qm:#x} alpha {alpha_byte:#x}"
                            );
                        }
                    }
                }
            }
        }

        // An empty mask leaves `out` untouched, matching `sample_into`'s early return.
        let tex = gradient(4, 4);
        let state = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
        let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
        let mut untouched = [[3u8; 4]; 16];
        assert!(unit.sample_u8_packed_4quads(&u, &v, 0, 0xFF, &mut untouched));
        assert_eq!(untouched, [[3u8; 4]; 16]);

        // Negative controls: huge UVs and mirrored wraps decline the packed fast path.
        let huge = (Lane16::splat_f32(1e30), Lane16::splat_f32(0.5));
        let mut out = [[0u8; 4]; 16];
        assert!(!unit.sample_u8_packed_4quads(&huge.0, &huge.1, 0xF, 0, &mut out));
        let mirror = linear_pot_state(WrapMode::MirroredRepeat, WrapMode::Repeat);
        let mirror_unit = resolve_fast_2d(&tex, &mirror).expect("mirror unit");
        assert!(!mirror_unit.sample_u8_packed_4quads(&u, &v, 0xF, 0, &mut out));
    }

    /// `resolve_fast_2d` accepts exactly the shapes the fixed-point POT kernel handles.
    #[test]
    fn resolve_fast_2d_rejects_non_pot_and_filtered_units() {
        let tex = gradient(8, 8);
        assert!(
            resolve_fast_2d(&tex, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat)).is_some()
        );
        assert!(resolve_fast_2d(
            &tex,
            &linear_pot_state(WrapMode::ClampToEdge, WrapMode::MirroredRepeat)
        )
        .is_some());

        let mut nearest = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
        nearest.min_filter = FilterMode::Nearest;
        nearest.mag_filter = FilterMode::Nearest;
        assert!(
            resolve_fast_2d(&tex, &nearest).is_none(),
            "nearest has its own kernel"
        );

        let mut dual = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
        dual.mag_filter = FilterMode::Nearest;
        assert!(
            resolve_fast_2d(&tex, &dual).is_none(),
            "dual filter reads derivatives"
        );

        let mut mips = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
        mips.mip_filter = MipFilterMode::Nearest;
        assert!(
            resolve_fast_2d(&two_level_texture(), &mips).is_none(),
            "a two-level chain picks the level per quad"
        );

        let npot = gradient(6, 6);
        assert!(
            resolve_fast_2d(&npot, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat)).is_none(),
            "NPOT has no fixed-point POT kernel"
        );

        let mut srgb = upload_rgba8(8, 8, &[128u8; 8 * 8 * 4]);
        srgb.faces[0][0].format = TexFormat::Srgb8Alpha8;
        assert!(
            resolve_fast_2d(&srgb, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat)).is_none(),
            "sRGB keeps the decode path"
        );
    }

    #[test]
    fn sample_u8_nearest_pot_4quads_matches_general_nearest() {
        let wraps = [WrapMode::Repeat, WrapMode::ClampToEdge];
        let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
        let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
        let v = Lane16::from_array(core::array::from_fn(|i| coords[(i * 3 + 1) % coords.len()]));
        for &(w, h) in &[(4u32, 4u32), (8, 2), (2, 8), (1, 1)] {
            let (level, _) = paired_levels(w, h);
            let TexelData::U8(bytes) = &level.data else {
                unreachable!("u8 level")
            };
            let pixels = bytes.as_chunks::<4>().0;
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let ws = FastWrap::new(axis_wrap(w, wrap_s)).expect("fast wrap");
                    let wt = FastWrap::new(axis_wrap(h, wrap_t)).expect("fast wrap");
                    for qm in [0xF, 0b0101, 0b1010] {
                        let mut out = [Lane16::splat_f32(9.0); 4];
                        sample_u8_nearest_pot_4quads(pixels, w, h, ws, wt, &u, &v, qm, &mut out);
                        for q in 0..4 {
                            if qm & (1 << q) == 0 {
                                assert_eq!(out[0].0[q].to_f32s(), [9.0; 4], "quad {q} untouched");
                                continue;
                            }
                            let want = sample_u8_nearest_quad(
                                pixels,
                                w as usize,
                                ws.axis(),
                                wt.axis(),
                                u.0[q].to_f32s(),
                                v.0[q].to_f32s(),
                                w,
                                h,
                            );
                            for c in 0..4 {
                                assert_eq!(
                                    out[c].0[q].to_bits(),
                                    want[c].to_bits(),
                                    "{w}x{h} {wrap_s:?} {wrap_t:?} q{q} c{c}"
                                );
                            }
                        }
                    }
                }
            }
        }

        // Negative control: repeat and clamp must disagree outside `[0, 1)`.
        let (level, _) = paired_levels(4, 4);
        let TexelData::U8(bytes) = &level.data else {
            unreachable!("u8 level")
        };
        let pixels = bytes.as_chunks::<4>().0;
        let u = Lane16::splat_f32(1.25);
        let v = Lane16::splat_f32(0.5);
        let mut repeat = [Lane16::zero(); 4];
        let mut clamp = [Lane16::zero(); 4];
        sample_u8_nearest_pot_4quads(
            pixels,
            4,
            4,
            FastWrap::PotRepeat(3),
            FastWrap::PotRepeat(3),
            &u,
            &v,
            0xF,
            &mut repeat,
        );
        sample_u8_nearest_pot_4quads(
            pixels,
            4,
            4,
            FastWrap::Clamp(3),
            FastWrap::Clamp(3),
            &u,
            &v,
            0xF,
            &mut clamp,
        );
        assert_ne!(
            repeat[0].0[0].to_f32s()[0].to_bits(),
            clamp[0].0[0].to_f32s()[0].to_bits(),
            "repeat and clamp must select different texels"
        );
    }

    /// The 16-wide nearest dispatch must equal per-quad `sample_2d` for POT textures.
    #[test]
    fn nearest_pot_batch_matches_per_quad_sample_2d() {
        let tex = gradient(8, 8);
        let u = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 7.0) * 0.17));
        let v = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 3.0) * 0.11));
        let active =
            Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(11.0));
        for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
            let state = nearest_state(wrap);
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &active, &mut batch);
            for q in 0..4 {
                let expected = if active.0[q].any_true() {
                    bound.sample_2d(0, u.0[q], v.0[q])
                } else {
                    [Lane4::zero(); 4]
                };
                for c in 0..4 {
                    assert_eq!(
                        batch[c].0[q].to_bits(),
                        expected[c].to_bits(),
                        "{wrap:?} q{q} c{c}"
                    );
                }
            }
        }
    }

    /// Uploads one POT U8 2D texture with the `sizes` mip chain, largest first.
    fn upload_u8_chain(sizes: &[u32]) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        for (level, &size) in sizes.iter().enumerate() {
            let (data, _) = paired_levels(size, size);
            let TexelData::U8(bytes) = data.data else {
                unreachable!("paired_levels is u8")
            };
            tex.upload_2d(
                0,
                level,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("mip level");
        }
        tex
    }

    /// Packs one 4-lane value per batch slot, so each slot is its own quad.
    fn lanes16(quads: &[[f32; 4]]) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_f32s(quads[q][0], quads[q][1], quads[q][2], quads[q][3])
        }))
    }

    /// Compares one 16-wide batch with the per-quad 4-wide sampler, bit for bit.
    fn assert_batch_matches_quads(
        batch: &[Lane16; 4],
        active: &Lane16,
        expected: impl Fn(usize) -> [Lane4; 4],
        case: &str,
    ) {
        for q in 0..4 {
            let want = if active.0[q].any_true() {
                expected(q)
            } else {
                [Lane4::zero(); 4]
            };
            for c in 0..4 {
                assert_eq!(
                    batch[c].0[q].to_bits(),
                    want[c].to_bits(),
                    "{case} q{q} c{c}: {} vs {}",
                    batch[c].0[q].to_f32s()[0],
                    want[c].to_f32s()[0],
                );
            }
        }
    }

    /// `rho_sq <= 1` skips the mip selection exactly; anything above it must still blend.
    #[test]
    fn magnified_rho_bypass_is_exact_and_keeps_mip_negative_controls() {
        let tex = upload_u8_chain(&[8, 4, 2]);
        let active = Lane16::all_ones();
        // One texel of step on the 8-texel axis is `rho_sq == 1.0` exactly.
        let quads: [(&str, [f32; 4], [f32; 4]); 5] = [
            ("rho_sq == 0", [0.25; 4], [0.25; 4]),
            ("rho_sq == 1", [0.25, 0.375, 0.25, 0.375], [0.25; 4]),
            ("rho_sq < 1", [0.25, 0.3749, 0.25, 0.3749], [0.25; 4]),
            ("rho_sq > 1", [0.25, 0.3751, 0.25, 0.3751], [0.25; 4]),
            ("NaN uv", [f32::NAN; 4], [0.25; 4]),
        ];
        for (name, us, vs) in quads {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            let rho = quad_rho_sq(u, v, 8, 8);
            match name {
                "rho_sq == 0" => assert_eq!(rho, 0.0, "{name}"),
                "rho_sq == 1" => assert_eq!(rho, 1.0, "{name}"),
                "rho_sq < 1" => assert!(rho < 1.0, "{name}: {rho}"),
                "rho_sq > 1" => assert!(rho > 1.0 && rho < 2.0, "{name}: {rho}"),
                _ => assert!(rho.is_nan(), "{name}: {rho}"),
            }
        }
        let filters = [
            (
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Nearest,
                FilterMode::Nearest,
                MipFilterMode::Nearest,
            ),
            (
                FilterMode::Nearest,
                FilterMode::Linear,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Linear,
                FilterMode::Nearest,
                MipFilterMode::Linear,
            ),
        ];
        // `min_lod > 0` lifts a magnified quad off level 0, so the bypass must not fire.
        for min_lod in [-1000.0f32, -2.0, 0.0, 0.5] {
            for &(min_filter, mag_filter, mip_filter) in &filters {
                let state = SamplerState {
                    min_filter,
                    mag_filter,
                    mip_filter,
                    min_lod,
                    wrap_s: WrapMode::Repeat,
                    wrap_t: WrapMode::Repeat,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                for (name, us, vs) in quads {
                    let u = lanes16(&[us; 4]);
                    let v = lanes16(&[vs; 4]);
                    let mut batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                    assert_batch_matches_quads(
                        &batch,
                        &active,
                        |q| bound.sample_2d(0, u.0[q], v.0[q]),
                        &format!("{state:?} {name}"),
                    );
                }
            }
        }
        // The bypass result is the explicit level-0 sample, and the `min_lod` control is not.
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let u = Lane4::from_f32s(0.25, 0.375, 0.25, 0.375);
        let v = Lane4::splat_f32(0.25);
        let level0 = tex.sample_2d_lod(&state, u, v, Lane4::zero());
        let bypass = tex.sample_2d(&state, u, v);
        for c in 0..4 {
            assert_eq!(bypass[c].to_bits(), level0[c].to_bits(), "channel {c}");
        }
        let lifted = tex.sample_2d(
            &SamplerState {
                min_lod: 0.5,
                ..state
            },
            u,
            v,
        );
        let blends = (0..4).any(|c| lifted[c].to_bits() != level0[c].to_bits());
        assert!(
            blends,
            "min_lod = 0.5 must blend mip 1 in, not reuse level 0"
        );
        // One ulp of step above the boundary must take the mip path as well.
        let above = Lane4::from_f32s(0.25, 0.3751, 0.25, 0.3751);
        let mip = tex.sample_2d(&state, above, v);
        let mip_level0 = tex.sample_2d_lod(&state, above, v, Lane4::zero());
        assert!(
            (0..4).any(|c| mip[c].to_bits() != mip_level0[c].to_bits()),
            "rho_sq = 1.0 + ulp must blend mip 1"
        );
    }

    /// Quads that share both mip levels blend in one 16-wide pass, exactly as per quad.
    #[test]
    fn trilinear_quad_batch_matches_per_quad_and_handles_mixed_levels() {
        let tex = upload_u8_chain(&[16, 8, 4, 2]);
        let active = Lane16::all_ones();
        // One 2x2 quad per slot: u steps by `step` texels, v is constant, so `rho_sq` is
        // `step^2` and the quad LOD is `log2(step)`. The first three share levels 0/1.
        let quads = |steps: [f32; 4]| {
            let mut us = [[0.0f32; 4]; 4];
            let mut vs = [[0.375f32; 4]; 4];
            for q in 0..4 {
                let s = steps[q] / 16.0;
                us[q] = [0.25, 0.25 + s, 0.25, 0.25 + s];
                vs[q] = [0.375; 4];
            }
            (lanes16(&us), lanes16(&vs))
        };
        for steps in [[1.1f32, 1.4, 1.7, 1.9], [1.1, 1.4, 1.7, 2.5]] {
            let (u, v) = quads(steps);
            let lods: [f32; 4] = core::array::from_fn(|q| quad_lod_uniform(u.0[q], v.0[q], 16, 16));
            let levels: [(usize, usize); 4] = core::array::from_fn(|q| {
                let (lo, hi, _) = mip_levels(lods[q], MipFilterMode::Linear, 3);
                (lo, hi)
            });
            if steps[3] < 2.0 {
                assert!(
                    levels.iter().all(|&(lo, hi)| lo == 0 && hi == 1),
                    "{levels:?}"
                );
                assert!(lods[0] != lods[1] && lods[1] != lods[2], "{lods:?}");
            } else {
                assert_eq!(levels[3], (1, 2), "the last quad must leave levels 0/1");
            }
            for &(min_filter, mag_filter, mip_filter) in &[
                (
                    FilterMode::Linear,
                    FilterMode::Linear,
                    MipFilterMode::Linear,
                ),
                (
                    FilterMode::Nearest,
                    FilterMode::Nearest,
                    MipFilterMode::Linear,
                ),
                (
                    FilterMode::Linear,
                    FilterMode::Linear,
                    MipFilterMode::Nearest,
                ),
            ] {
                let state = SamplerState {
                    min_filter,
                    mag_filter,
                    mip_filter,
                    wrap_s: WrapMode::Repeat,
                    wrap_t: WrapMode::ClampToEdge,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                assert_batch_matches_quads(
                    &batch,
                    &active,
                    |q| bound.sample_2d(0, u.0[q], v.0[q]),
                    &format!("{state:?} {steps:?}"),
                );
            }
        }
        // Negative control: the blend must not be a level-0 sample.
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let (u, v) = quads([1.1, 1.4, 1.7, 1.9]);
        let blended = tex.sample_2d(&state, u.0[1], v.0[1]);
        let level0 = tex.sample_2d_lod(&state, u.0[1], v.0[1], Lane4::zero());
        assert!(
            (0..4).any(|c| blended[c].to_bits() != level0[c].to_bits()),
            "the trilinear batch must blend mip 1 in"
        );
    }

    /// Explicit-LOD batches take the 16-wide path for uniform levels only.
    #[test]
    fn sample_2d_lod_16_batches_uniform_levels_and_keeps_per_lane_lods() {
        let tex = upload_u8_chain(&[8, 4, 2]);
        let active = Lane16::all_ones();
        let us = [0.13f32, 0.37, 0.61, 0.89];
        let vs = [0.21f32, 0.43, 0.67, 0.93];
        let u = lanes16(&[[us[0]; 4], [us[1]; 4], [us[2]; 4], [us[3]; 4]]);
        let v = lanes16(&[[vs[0]; 4], [vs[1]; 4], [vs[2]; 4], [vs[3]; 4]]);
        let per_quad = [
            Lane4::from_f32s(0.2, 0.2, 0.2, 0.2),
            Lane4::from_f32s(0.4, 0.4, 0.4, 0.4),
            Lane4::from_f32s(0.6, 0.6, 0.6, 0.6),
            Lane4::from_f32s(0.8, 0.8, 0.8, 0.8),
        ];
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::MirroredRepeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
        ];
        let cases: [(&str, Lane16); 4] = [
            ("uniform level", Lane16([Lane4::splat_f32(0.25); 4])),
            (
                "per-lane fractions",
                Lane16([Lane4::from_f32s(0.2, 0.8, 0.2, 0.8); 4]),
            ),
            ("per-quad levels", Lane16(per_quad)),
            (
                "straddling and mixed",
                Lane16([
                    Lane4::from_f32s(0.9, 1.1, 0.9, 1.1),
                    Lane4::from_f32s(-0.5, 0.5, -0.5, 0.5),
                    Lane4::zero(),
                    Lane4::from_f32s(f32::NAN, f32::NAN, f32::NAN, f32::NAN),
                ]),
            ),
        ];
        for state in states {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for (name, lod) in cases {
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
                assert_batch_matches_quads(
                    &batch,
                    &active,
                    |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                    &format!("{state:?} {name}"),
                );
            }
        }
        // Negative control: a uniform 0.5 blend is not the level-0 sample.
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..SamplerState::default()
        };
        let half = tex.sample_2d_lod(&state, u.0[0], v.0[0], Lane4::splat_f32(0.5));
        let level0 = tex.sample_2d_lod(&state, u.0[0], v.0[0], Lane4::zero());
        assert!(
            (0..4).any(|c| half[c].to_bits() != level0[c].to_bits()),
            "lod = 0.5 must blend mip 1 in"
        );
    }

    /// The 4-lane face projection must match `cube_face` lane for lane, bits included.
    #[test]
    fn cube_face_quad_matches_the_scalar_projection() {
        let dirs: [[f32; 3]; 24] = [
            [1.0, 0.2, 0.1],
            [-1.0, 0.2, 0.1],
            [0.2, 1.0, 0.1],
            [0.2, -1.0, 0.1],
            [0.1, 0.2, 1.0],
            [0.1, 0.2, -1.0],
            // Ties resolve to the earlier axis, as the scalar table does.
            [1.0, 1.0, 0.5],
            [1.0, 0.5, 1.0],
            [0.5, 1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, -1.0, -0.5],
            // Degenerate, non-finite and subnormal directions take the face centre.
            [0.0, 0.0, 0.0],
            [-0.0, -0.0, -0.0],
            [f32::INFINITY, 1.0, 0.0],
            [f32::NEG_INFINITY, 1.0, 0.0],
            [f32::NAN, 0.0, 1.0],
            [f32::NAN, f32::NAN, f32::NAN],
            [1e-30, 0.0, 0.0],
            [1e-30, -1e-30, 1e-30],
            [f32::MAX, 1.0, 1.0],
            [-f32::MAX, 1.0, 1.0],
            [3.5, -2.25, 0.75],
            [-0.125, 4.0, -9.5],
            [0.5, 0.5, -0.5],
        ];
        for chunk in dirs.chunks(4) {
            let x = Lane4::from_f32s(chunk[0][0], chunk[1][0], chunk[2][0], chunk[3][0]);
            let y = Lane4::from_f32s(chunk[0][1], chunk[1][1], chunk[2][1], chunk[3][1]);
            let z = Lane4::from_f32s(chunk[0][2], chunk[1][2], chunk[2][2], chunk[3][2]);
            let (face, s, t) = cube_face_quad(x, y, z);
            let (faces, ss, ts) = (face.to_f32s(), s.to_f32s(), t.to_f32s());
            for i in 0..4 {
                let d = chunk[i];
                let (want_face, want_s, want_t) = cube_face(d[0], d[1], d[2]);
                assert_eq!(faces[i] as usize, want_face, "{d:?} face");
                // A NaN result has no defined payload, so only its NaN-ness is compared.
                assert!(
                    (ss[i].is_nan() && want_s.is_nan()) || ss[i].to_bits() == want_s.to_bits(),
                    "{d:?} s: {} vs {want_s}",
                    ss[i]
                );
                assert!(
                    (ts[i].is_nan() && want_t.is_nan()) || ts[i].to_bits() == want_t.to_bits(),
                    "{d:?} t: {} vs {want_t}",
                    ts[i]
                );
            }
        }
    }

    /// Cube batches stay bit-exact for same-face, cross-face and trilinear quads.
    #[test]
    fn sample_cube_16_mipmapped_and_cross_face_is_bit_exact() {
        let tex = mipmapped_cube(8);
        let mut quads = Vec::new();
        for face in 0..6 {
            quads.push(face_quad(face, -0.45, -0.35, 0.5, 0.45));
        }
        // A quad across the +X/+Y seam, and one near the +Z face centre.
        quads.push(([1.0, 0.2, 1.0, 0.3], [0.2, 1.0, 0.3, 1.0], [0.1; 4]));
        quads.push(([0.0, 0.1, -0.1, 0.2], [0.0, 0.0, 0.1, 0.1], [1.0; 4]));
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Nearest,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::MirroredRepeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::None,
                mag_filter: FilterMode::Nearest,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
        ];
        for state in states {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for batch in quads.chunks(4) {
                let xs: [[f32; 4]; 4] = core::array::from_fn(|i| batch[i].0);
                let ys: [[f32; 4]; 4] = core::array::from_fn(|i| batch[i].1);
                let zs: [[f32; 4]; 4] = core::array::from_fn(|i| batch[i].2);
                let (xs, ys, zs) = (lanes16(&xs), lanes16(&ys), lanes16(&zs));
                let active = Lane16::all_ones();
                let mut out = [Lane16::zero(); 4];
                bound.sample_cube_16(0, &xs, &ys, &zs, &active, &mut out);
                assert_batch_matches_quads(
                    &out,
                    &active,
                    |q| bound.sample_cube(0, xs.0[q], ys.0[q], zs.0[q]),
                    &format!("{state:?} batch {batch:?}"),
                );
            }
            // Small-step same-face quads are within one U8 step of the scalar reference.
            for face in 0..6 {
                let (xs, ys, zs) = face_quad(face, -0.3, -0.2, 0.4, 0.4);
                let (xq, yq, zq) = (lanes16(&[xs; 4]), lanes16(&[ys; 4]), lanes16(&[zs; 4]));
                let active = Lane16::all_ones();
                let mut out = [Lane16::zero(); 4];
                bound.sample_cube_16(0, &xq, &yq, &zq, &active, &mut out);
                for q in 0..4 {
                    let want = cube_explicit_lod(&tex, &state, xs, ys, zs);
                    for c in 0..4 {
                        assert_close(
                            out[c].0[q].to_f32s()[0],
                            want[c].to_f32s()[0],
                            FIXED_STEP,
                            &format!("{state:?} face {face} q{q} c{c}"),
                        );
                    }
                }
            }
        }
    }

    /// Mirrored repeat taps must match the scalar `wrap_coord` at every boundary, POT and NPOT.
    #[test]
    fn mirrored_repeat_pot_and_npot_match_the_scalar_reference() {
        let us = [
            -1.25f32, -1.0, -0.5, -0.01, 0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5,
        ];
        for (w, h) in [(8, 8), (6, 6)] {
            let tex = gradient(w, h);
            let level = &tex.faces[0][0];
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: MipFilterMode::None,
                    wrap_s: WrapMode::MirroredRepeat,
                    wrap_t: WrapMode::ClampToEdge,
                    ..SamplerState::default()
                };
                let tol = if filter == FilterMode::Nearest {
                    0.0
                } else {
                    FIXED_STEP
                };
                for chunk in us.chunks(4) {
                    let mut quads = [[0.0f32; 4]; 4];
                    for (q, &u) in chunk.iter().enumerate() {
                        quads[q] = [u; 4];
                    }
                    let u = lanes16(&quads);
                    let v = lanes16(&[[0.3f32; 4]; 4]);
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    let mut batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                    for (q, &u0) in chunk.iter().enumerate() {
                        let want = sample_level(level, u0, 0.3, filter, state.wrap_s, state.wrap_t);
                        for c in 0..4 {
                            assert_close(
                                batch[c].0[q].to_f32s()[0],
                                want[c],
                                tol,
                                &format!("{w}x{h} {filter:?} u={u0} q{q} c{c}"),
                            );
                        }
                    }
                }
            }
        }
        // Exact nearest parity for the GLES `mirror(i)` table on a 4-texel axis.
        let tex = gradient(4, 4);
        let state = nearest_state(WrapMode::MirroredRepeat);
        for (u, red) in [
            (-1.25, 192u32),
            (-1.0, 192),
            (-0.5, 64),
            (-0.01, 0),
            (0.0, 0),
            (1.0, 192),
            (1.5, 64),
            (2.0, 0),
            (2.5, 128),
        ] {
            assert_eq!(red_u8(sample(&tex, &state, u, 0.1)), red, "u = {u}");
        }
    }

    /// Uniform `lod <= 0` batches bypass level selection; varying LODs keep the per-lane path.
    #[test]
    fn magnified_lod_batch_bypasses_level_select_and_keeps_varying_lods() {
        let tex = upload_u8_chain(&[8, 4, 2]);
        let active = Lane16::all_ones();
        let us = [[0.13f32; 4], [0.37; 4], [0.61; 4], [0.89; 4]];
        let vs = [[0.21f32; 4], [0.43; 4], [0.67; 4], [0.93; 4]];
        let u = lanes16(&us);
        let v = lanes16(&vs);
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Nearest,
                wrap_s: WrapMode::MirroredRepeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
        ];
        for state in states {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for lod_value in [-2.0f32, -0.5, 0.0] {
                let lod = Lane16([Lane4::splat_f32(lod_value); 4]);
                assert!(lod_le_zero(&lod, 0xF), "lod {lod_value}");
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
                assert_batch_matches_quads(
                    &batch,
                    &active,
                    |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                    &format!("{state:?} lod {lod_value}"),
                );
            }
            let integer = Lane16([Lane4::splat_f32(1.0); 4]);
            assert_eq!(uniform_integer_lod(&integer, 0xF, &state, 2), Some(1));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_lod_16(0, &u, &v, &integer, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d_lod(0, u.0[q], v.0[q], integer.0[q]),
                &format!("{state:?} integer lod"),
            );
            let level0 = bound.sample_2d_lod(0, u.0[0], v.0[0], Lane4::zero());
            assert!(
                (0..4).any(|c| batch[c].0[0].to_bits() != level0[c].to_bits()),
                "a uniform integer LOD must not reuse level 0"
            );
            // Negative controls: straddling and per-lane LODs must take the per-lane path.
            let varying = Lane16([
                Lane4::from_f32s(0.4, 0.9, 1.2, 1.6),
                Lane4::from_f32s(-0.5, 0.5, -0.5, 0.5),
                Lane4::from_f32s(1.0, 1.0, 1.0, 1.0),
                Lane4::from_f32s(f32::NAN, 2.0, 0.0, 1.5),
            ]);
            assert!(!lod_le_zero(&varying, 0xF));
            assert_eq!(uniform_integer_lod(&varying, 0xF, &state, 2), None);
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_lod_16(0, &u, &v, &varying, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d_lod(0, u.0[q], v.0[q], varying.0[q]),
                &format!("{state:?} varying lods"),
            );
        }
        // `min_lod > 0` lifts the LOD off level 0, so the magnification bypass must not fire.
        let lifted = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            min_lod: 0.5,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, lifted));
        let lod = Lane16([Lane4::splat_f32(-2.0); 4]);
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
        assert_batch_matches_quads(
            &batch,
            &active,
            |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
            "min_lod lifted",
        );
        let level0 = sample_level(
            &tex.faces[0][0],
            u.0[0].to_f32s()[0],
            v.0[0].to_f32s()[0],
            FilterMode::Linear,
            lifted.wrap_s,
            lifted.wrap_t,
        );
        assert!(
            (0..4).any(|c| batch[c].0[0].to_f32s()[0] != level0[c]),
            "min_lod = 0.5 must blend mip 1 in"
        );
    }

    /// Divergent mip quads that share a level pair group together and stay per-quad exact.
    #[test]
    fn divergent_mip_quads_group_shared_levels_and_match_per_quad() {
        let tex = upload_u8_chain(&[16, 8, 4, 2]);
        let active = Lane16::all_ones();
        // `step` texels of u derivative on the 16-texel base gives quad LOD `log2(step)`.
        let steps = [1.1f32, 1.4, 2.5, 2.8];
        let mut us = [[0.0f32; 4]; 4];
        for q in 0..4 {
            let s = steps[q] / 16.0;
            us[q] = [0.25, 0.25 + s, 0.25, 0.25 + s];
        }
        let u = lanes16(&us);
        let v = lanes16(&[[0.375f32; 4]; 4]);
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::Linear,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Nearest,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            },
        ];
        for state in states {
            let levels: [(usize, usize); 4] = core::array::from_fn(|q| {
                let lod = state.clamp_lod(quad_lod_uniform(u.0[q], v.0[q], 16, 16));
                let (lo, hi, _) = mip_levels(lod, state.mip_filter, 3);
                (lo, hi)
            });
            // Negative control: the batch really is divergent, in two pairs.
            assert_eq!(levels[0], levels[1], "{levels:?}");
            assert_eq!(levels[2], levels[3], "{levels:?}");
            assert_ne!(levels[0], levels[2], "{levels:?}");
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d(0, u.0[q], v.0[q]),
                &format!("{state:?} {levels:?}"),
            );
        }
    }

    /// Batched texel fetches hoist level 0, zero out-of-range texels, and honour the mask.
    #[test]
    fn texel_fetch_2d_16_batches_in_bounds_and_zeroes_out_of_bounds() {
        let tex = gradient(8, 8);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, SamplerState::default()));
        let xs = [
            [-1.0f32, 0.0, 3.0, 7.0],
            [1.5, 7.0, 8.0, 2.0],
            [0.0, 4.0, 6.0, 1.0],
            [3.0, 5.0, 7.0, 9.0],
        ];
        let ys = [
            [0.0f32, 2.0, 8.0, 7.0],
            [1.0, 3.0, 0.0, 5.0],
            [0.0, 7.0, 7.0, 1.0],
            [2.0, 4.0, 6.0, 8.0],
        ];
        let x = lanes16(&xs);
        let y = lanes16(&ys);
        let active = Lane16::all_ones();
        let mut out = [Lane16::zero(); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &active, &mut out);
        for q in 0..4 {
            for l in 0..4 {
                let (ix, iy) = (xs[q][l], ys[q][l]);
                let in_bounds = (0.0..8.0).contains(&ix) && (0.0..8.0).contains(&iy);
                let want = if in_bounds {
                    let x4 = Lane4::splat_f32(ix);
                    let y4 = Lane4::splat_f32(iy);
                    tex.texel_fetch_2d(x4, y4, Lane4::zero())[0].to_f32s()[0]
                } else {
                    0.0
                };
                assert_eq!(out[0].0[q].to_f32s()[l], want, "q{q} l{l} ({ix}, {iy})");
            }
        }
        // The out-of-range lane is `[0, 0, 0, 0]`, not the clamped edge texel.
        let out_of_range =
            tex.texel_fetch_2d(Lane4::splat_f32(-1.0), Lane4::splat_f32(8.0), Lane4::zero());
        assert_eq!(out[1].0[0].to_f32s()[0], 0.0);
        for channel in out_of_range {
            assert_eq!(
                channel.to_f32s(),
                [0.0; 4],
                "out-of-range texelFetch is zero"
            );
        }
        // Partial mask: inactive quads are cleared even when `out` arrives dirty.
        let mut out = [Lane16::splat_f32(7.0); 4];
        let active = Lane16::from_array(core::array::from_fn(|i| {
            if i < 4 || (8..12).contains(&i) {
                1.0
            } else {
                0.0
            }
        }))
        .gt(Lane16::zero());
        bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &active, &mut out);
        for q in [1usize, 3] {
            for (c, channel) in out.iter().enumerate() {
                assert_eq!(channel.0[q].to_f32s(), [0.0; 4], "inactive q{q} c{c}");
            }
        }
        assert_eq!(out[0].0[0].to_f32s()[0], 0.0);
        // Varying LOD keeps the per-lane fetch, which zeroes out-of-range texels too.
        let chain = upload_u8_chain(&[8, 4, 2]);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &chain, SamplerState::default()));
        let lod = lanes16(&[[0.0f32, 1.0, 2.0, 0.0]; 4]);
        let xs = [[0.0f32, 1.0, 1.0, 7.0]; 4];
        let ys = [[0.0f32, 1.0, 0.0, 7.0]; 4];
        let (x, y) = (lanes16(&xs), lanes16(&ys));
        let mut out = [Lane16::zero(); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &lod, &Lane16::all_ones(), &mut out);
        for q in 0..4 {
            let want = chain.texel_fetch_2d(x.0[q], y.0[q], lod.0[q]);
            for c in 0..4 {
                assert_eq!(
                    out[c].0[q].to_bits(),
                    want[c].to_bits(),
                    "varying lod q{q} c{c}"
                );
            }
        }
        // A varying LOD that lands out of range on its level is `[0, 0, 0, 0]` as well.
        let lod2 = lanes16(&[[2.0f32; 4]; 4]);
        let xo = lanes16(&[[0.0f32, 5.0, 1.0, 2.0]; 4]);
        let yo = lanes16(&[[0.0f32; 4]; 4]);
        let mut out = [Lane16::splat_f32(7.0); 4];
        bound.texel_fetch_2d_16(0, &xo, &yo, &lod2, &Lane16::all_ones(), &mut out);
        assert_eq!(
            out[0].0[0].to_f32s()[1],
            0.0,
            "lod 2, x = 5 is out of range"
        );
        assert_ne!(out[0].0[0].to_f32s()[2], 0.0, "lod 2, x = 1 is in range");
        // An unbound slot keeps the opaque-black default for active quads.
        let empty = BoundSamplers::new();
        let mut out = [Lane16::zero(); 4];
        empty.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &Lane16::all_ones(), &mut out);
        assert_eq!(out[3].0[0].to_f32s(), [1.0; 4]);
        // `texelFetch` indexes stored levels directly; `base_level` must not shift it.
        let mut bound = BoundSamplers::new();
        let shifted = SamplerState {
            base_level: 1,
            ..SamplerState::default()
        };
        assert!(bound.bind(0, &chain, shifted));
        let mut out = [Lane16::zero(); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &Lane16::all_ones(), &mut out);
        let want = chain.texel_fetch_2d(x.0[0], y.0[0], Lane4::zero());
        for (c, channel) in want.iter().enumerate() {
            assert_eq!(out[c].0[0].to_bits(), channel.to_bits(), "base_level c{c}");
        }
    }

    /// RGBA32F and depth32F single levels take the SIMD kernel, bit-identical to the scalar path.
    #[test]
    fn rgba32f_and_depth32f_single_levels_match_the_scalar_reference() {
        let mut rgba = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut rgba, 8, 8);
        let mut depth = Texture::new(TextureTarget::Tex2D);
        let depths: Vec<f32> = (0..64).map(|i| (i as f32) * (1.0 / 64.0)).collect();
        depth
            .upload_depth_f32(0, 0, 8, 8, &depths)
            .expect("depth level");
        let us = [[0.13f32; 4], [0.37; 4], [0.61; 4], [0.89; 4]];
        let vs = [[0.21f32; 4], [0.43; 4], [0.67; 4], [0.93; 4]];
        let u = lanes16(&us);
        let v = lanes16(&vs);
        let active = Lane16::all_ones();
        let lod = Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 - 1.0));
        for tex in [&rgba, &depth] {
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for wrap in [
                    WrapMode::Repeat,
                    WrapMode::ClampToEdge,
                    WrapMode::MirroredRepeat,
                ] {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: MipFilterMode::None,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, tex, state));
                    let mut batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                    let mut lod_batch = [Lane16::zero(); 4];
                    bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut lod_batch);
                    let level = &tex.faces[0][0];
                    // A mirrored axis flips in float space, so it gets a 1e-5 tolerance.
                    let tol = if wrap == WrapMode::MirroredRepeat {
                        1e-5
                    } else {
                        0.0
                    };
                    for q in 0..4 {
                        for l in 0..4 {
                            let want = sample_level(level, us[q][l], vs[q][l], filter, wrap, wrap);
                            for (c, &value) in want.iter().enumerate() {
                                assert_close(
                                    batch[c].0[q].to_f32s()[l],
                                    value,
                                    tol,
                                    &format!("{filter:?} {wrap:?} q{q} l{l} c{c}"),
                                );
                                assert_close(
                                    lod_batch[c].0[q].to_f32s()[l],
                                    value,
                                    tol,
                                    &format!("lod {filter:?} {wrap:?} q{q} l{l} c{c}"),
                                );
                            }
                        }
                    }
                }
            }
        }
        // Negative control: the float path keeps raw values, not U8-quantized ones.
        let state = SamplerState::default();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &rgba, state));
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &active, &mut batch);
        let raw = batch[0].0[0].to_f32s()[0];
        assert!(
            (raw * 255.0).fract() > 1e-3,
            "float sample {raw} was quantized"
        );
    }

    /// Depth32F, R32F and RGBA32F single levels stay bit-exact to the scalar sampler for both
    /// filters and wraps on POT and NPOT sizes, through both 16-lane entry points.
    #[test]
    fn depth_and_float_4quad_fast_paths_match_scalar_pot_npot() {
        let us = [
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let active = Lane16::all_ones();
        let lod = Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 - 1.0));
        for (w, h) in [(8u32, 8u32), (5, 3), (7, 2)] {
            let texels = (w * h) as usize;
            let mut depth = Texture::new(TextureTarget::Tex2D);
            let depths: Vec<f32> = (0..texels)
                .map(|i| (i as f32 + 0.25) / texels as f32)
                .collect();
            depth
                .upload_depth_f32(0, 0, w, h, &depths)
                .expect("depth level");

            let mut r32f = Texture::new(TextureTarget::Tex2D);
            let mut red_bytes = Vec::with_capacity(texels * 4);
            for i in 0..texels {
                red_bytes.extend_from_slice(&((i as f32 + 0.5) * 0.03125).to_le_bytes());
            }
            r32f.upload_2d_src(
                0,
                0,
                w,
                h,
                TexFormat::Rgba32F,
                0x1903,
                TexDataType::Float,
                Some(&red_bytes),
                UnpackParams::default(),
            )
            .expect("r32f level");

            let mut rgba = Texture::new(TextureTarget::Tex2D);
            push_float_level(&mut rgba, w, h);

            for tex in [&depth, &r32f, &rgba] {
                for filter in [FilterMode::Nearest, FilterMode::Linear] {
                    for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, tex, state));
                        let mut batch = [Lane16::zero(); 4];
                        let mut lod_batch = [Lane16::zero(); 4];
                        bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                        bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut lod_batch);
                        let level = &tex.faces[0][0];
                        for q in 0..4 {
                            for l in 0..4 {
                                let want =
                                    sample_level(level, us[q][l], vs[q][l], filter, wrap, wrap);
                                for (c, &value) in want.iter().enumerate() {
                                    let case =
                                        format!("{w}x{h} {filter:?} {wrap:?} q{q} l{l} c{c}");
                                    assert_eq!(
                                        batch[c].0[q].to_f32s()[l].to_bits(),
                                        value.to_bits(),
                                        "sample_2d_16 {case}"
                                    );
                                    assert_eq!(
                                        lod_batch[c].0[q].to_f32s()[l].to_bits(),
                                        value.to_bits(),
                                        "sample_2d_lod_16 {case}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Row-major reference for `masked_taps`: the same four texels, addressed without the
    /// POT shift/mask, so the bit tricks are proven equal to plain `y * w + x` indexing.
    fn masked_taps_row_major(
        pixels: &[[u8; 4]],
        w: usize,
        x: QuadAxis,
        y: QuadAxis,
    ) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let texel = |index: usize| u32::from_le_bytes(pixels.get(index).copied().unwrap_or([0; 4]));
        let mut p = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            let r0 = y0[l] * w;
            let r1 = y1[l] * w;
            p.0[l] = texel(r0 + x0[l]);
            p.1[l] = texel(r0 + x1[l]);
            p.2[l] = texel(r1 + x0[l]);
            p.3[l] = texel(r1 + x1[l]);
        }
        p
    }

    /// The masked POT gather must return the same words as row-major indexing.
    #[test]
    fn masked_pot_gathers_match_row_major_indexing_across_wraps() {
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for &(w, h) in &[(1u32, 1u32), (2, 2), (4, 4), (256, 256)] {
            let (level, _) = paired_levels(w, h);
            let TexelData::U8(bytes) = &level.data else {
                unreachable!("u8 level")
            };
            let pixels = bytes.as_chunks::<4>().0;
            let us = [0.5f32, 0.0, 1.0, 0.999];
            let vs = [0.5f32, 0.999, 0.0, 1.25];
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let Some(ws) = FastWrap::new(axis_wrap(w, wrap_s)) else {
                        continue;
                    };
                    let Some(wt) = FastWrap::new(axis_wrap(h, wrap_t)) else {
                        continue;
                    };
                    let (Some(x), Some(y)) = (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) else {
                        continue;
                    };
                    let masked = masked_taps(pixels, w.trailing_zeros(), x, y);
                    let row_major = masked_taps_row_major(pixels, w as usize, x, y);
                    assert_eq!(masked, row_major, "{w}x{h} {wrap_s:?} {wrap_t:?}");
                }
            }
        }
    }

    /// `RED`, `RG` and float single-channel uploads must expand alpha to `1.0`.
    #[test]
    fn red_and_r32f_uploads_expand_alpha_to_one() {
        let mut red = Texture::new(TextureTarget::Tex2D);
        red.upload_2d_src(
            0,
            0,
            2,
            1,
            TexFormat::R8,
            0x1903,
            TexDataType::UnsignedByte,
            Some(&[128, 64]),
            UnpackParams::default(),
        )
        .expect("RED upload");
        let (_, _, bytes) = red.copy_rgba8(0, 0).expect("level 0");
        assert_eq!(bytes, vec![128, 0, 0, 255, 64, 0, 0, 255]);

        let mut rg = Texture::new(TextureTarget::Tex2D);
        rg.upload_2d_src(
            0,
            0,
            1,
            1,
            TexFormat::Rg8,
            0x8227,
            TexDataType::UnsignedByte,
            Some(&[10, 20]),
            UnpackParams::default(),
        )
        .expect("RG upload");
        assert_eq!(
            rg.copy_rgba8(0, 0).expect("level 0").2,
            vec![10, 20, 0, 255]
        );

        let mut r32f = Texture::new(TextureTarget::Tex2D);
        let value = 0.25f32.to_le_bytes();
        r32f.upload_2d_src(
            0,
            0,
            1,
            1,
            TexFormat::R8,
            0x1903,
            TexDataType::Float,
            Some(&value),
            UnpackParams::default(),
        )
        .expect("R32F upload");
        let mut out = [0.0f32; 4];
        assert!(r32f.copy_level_rgba32f(0, 0, &mut out));
        assert_eq!(out, [0.25, 0.0, 0.0, 1.0]);

        // A short client buffer is rejected before any level is installed.
        let mut short = Texture::new(TextureTarget::Tex2D);
        assert_eq!(
            short.upload_2d_src(
                0,
                0,
                2,
                1,
                TexFormat::R8,
                0x1903,
                TexDataType::UnsignedByte,
                Some(&[1]),
                UnpackParams::default(),
            ),
            Err(0x0501)
        );
        assert!(!short.has_level(0, 0));
    }

    /// sRGB levels decode RGB through the exact LUT on sample and `texelFetch`.
    #[test]
    fn srgb8_alpha8_decodes_with_the_lut() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d_src(
            0,
            0,
            2,
            1,
            TexFormat::Srgb8Alpha8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&[128, 128, 128, 128, 255, 255, 255, 255]),
            UnpackParams::default(),
        )
        .expect("sRGB upload");
        let state = nearest_state(WrapMode::ClampToEdge);
        let first = sample_2d_at(&tex, &state, 0.25, 0.5);
        assert!((first[0] - 0.215_860_5).abs() < 1e-6, "r = {}", first[0]);
        assert!(
            (first[3] - 128.0 / 255.0).abs() < 1e-6,
            "alpha stays linear"
        );
        let second = sample_2d_at(&tex, &state, 0.75, 0.5);
        assert_eq!(second[0], 1.0);

        let fetch = tex.texel_fetch_2d(Lane4::splat_f32(0.0), Lane4::splat_f32(0.0), Lane4::zero());
        assert!((fetch[0].to_f32s()[0] - 0.215_860_5).abs() < 1e-6);
    }

    /// `texStorage2D` with `SRGB8_ALPHA8` must tag every level, so sampling decodes the LUT.
    #[test]
    fn allocate_storage_fmt_keeps_the_srgb_tag() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.allocate_storage_fmt(1, 1, 1, TexFormat::Srgb8Alpha8)
            .expect("storage");
        assert_eq!(tex.level_format(0, 0), Some(TexFormat::Srgb8Alpha8));
        assert!(!tex.is_float_or_int_level(0, 0));
        tex.sub_image_2d(
            0,
            0,
            0,
            0,
            1,
            1,
            TexFormat::Srgb8Alpha8,
            TexDataType::UnsignedByte,
            &[128, 128, 128, 255],
            UnpackParams::default(),
        )
        .expect("sub image");
        let state = nearest_state(WrapMode::ClampToEdge);
        let c = sample_2d_at(&tex, &state, 0.5, 0.5);
        assert!((c[0] - 0.215_860_5).abs() < 1e-6, "r = {}", c[0]);

        // Negative control: the same byte in an RGBA8 level decodes linearly.
        let mut linear = Texture::new(TextureTarget::Tex2D);
        linear
            .allocate_storage_fmt(1, 1, 1, TexFormat::Rgba8)
            .expect("storage");
        assert_eq!(linear.level_format(0, 0), Some(TexFormat::Rgba8));
        linear
            .sub_image_2d(
                0,
                0,
                0,
                0,
                1,
                1,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                &[128, 128, 128, 255],
                UnpackParams::default(),
            )
            .expect("sub image");
        let c = sample_2d_at(&linear, &state, 0.5, 0.5);
        assert!((c[0] - 128.0 / 255.0).abs() < 1e-6, "r = {}", c[0]);

        // Float and integer formats allocate `f32` texels; the legacy bool entry point maps to
        // the format whose storage it names.
        let mut float = Texture::new(TextureTarget::Tex2D);
        float
            .allocate_storage_fmt(1, 1, 1, TexFormat::Rgba32F)
            .expect("storage");
        assert_eq!(float.level_format(0, 0), Some(TexFormat::Rgba32F));
        assert!(float.is_float_or_int_level(0, 0));
        assert!(!float.is_float_or_int_level(0, 1));
        let mut legacy = Texture::new(TextureTarget::Tex2D);
        legacy.allocate_storage(1, 2, 2, true).expect("storage");
        assert_eq!(legacy.level_format(0, 0), Some(TexFormat::Rgba32F));
        assert!(legacy.is_float_or_int_level(0, 0));
        assert_eq!(Texture::new(TextureTarget::Tex2D).level_format(0, 0), None);
    }

    /// An FBO writeback must not strip the sRGB tag from the level it rewrites.
    #[test]
    fn fbo_writeback_keeps_the_srgb_tag() {
        let state = nearest_state(WrapMode::ClampToEdge);
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            1,
            1,
            TexFormat::Srgb8Alpha8,
            TexDataType::UnsignedByte,
            Some(&[128, 128, 128, 255]),
            UnpackParams::default(),
        )
        .expect("sRGB upload");
        let before = sample_2d_at(&tex, &state, 0.5, 0.5)[0];
        tex.upload_2d_flipped(0, 0, 1, 1, &[128, 128, 128, 255]);
        assert_eq!(tex.level_format(0, 0), Some(TexFormat::Srgb8Alpha8));
        let after = sample_2d_at(&tex, &state, 0.5, 0.5)[0];
        assert!((before - after).abs() < 1e-6, "{before} vs {after}");

        // The array writeback path keeps the tag and still decodes the layer.
        let mut array = Texture::new(TextureTarget::Tex2DArray);
        array
            .upload_3d(
                0,
                1,
                1,
                2,
                TexFormat::Srgb8Alpha8,
                0x1908,
                TexDataType::UnsignedByte,
                Some(&[128, 128, 128, 255, 128, 128, 128, 255]),
                UnpackParams::default(),
            )
            .expect("array upload");
        array.upload_layer_rgba8_flipped(0, 1, 1, 1, &[128, 128, 128, 255]);
        assert!(array.level_format(0, 0).is_some_and(|f| f.is_srgb()));
        let c = sample_array_lane(&array, &state, 0.5, 0.5, 1.0, 0.0);
        assert!((c[0] - 0.215_860_5).abs() < 1e-6, "layer r = {}", c[0]);

        // Negative control: an RGBA8 level stays RGBA8 and reads back linearly.
        let mut plain = Texture::new(TextureTarget::Tex2D);
        plain.upload_2d_flipped(0, 0, 1, 1, &[128, 128, 128, 255]);
        assert_eq!(plain.level_format(0, 0), Some(TexFormat::Rgba8));
        let c = sample_2d_at(&plain, &state, 0.5, 0.5)[0];
        assert!((c - 128.0 / 255.0).abs() < 1e-6, "r = {c}");
    }

    /// `texStorage3D` keeps every array layer at every level; only a 3D texture halves z.
    #[test]
    fn storage_3d_keeps_array_layers_and_halves_3d_depth() {
        let mut array = Texture::new(TextureTarget::Tex2DArray);
        array
            .storage_3d(4, TexFormat::Rgba8, 8, 8, 8)
            .expect("array storage");
        let depths: Vec<u32> = (0..4).map(|l| array.level_depth(0, l)).collect();
        assert_eq!(depths, vec![8, 8, 8, 8]);
        assert_eq!(array.level_dims(0, 3), Some((1, 1)));
        assert_eq!(array.level_bytes(0, 0), 8 * 8 * 8 * 4);

        let mut volume = Texture::new(TextureTarget::Tex3D);
        volume
            .storage_3d(4, TexFormat::Rgba8, 8, 8, 8)
            .expect("3d storage");
        let depths: Vec<u32> = (0..4).map(|l| volume.level_depth(0, l)).collect();
        assert_eq!(depths, vec![8, 4, 2, 1]);

        // An array's level count is bounded by its image size, not by the layer count.
        let mut flat = Texture::new(TextureTarget::Tex2DArray);
        assert_eq!(flat.storage_3d(4, TexFormat::Rgba8, 2, 2, 64), Err(0x0501));
        assert!(flat.storage_3d(2, TexFormat::Rgba8, 2, 2, 64).is_ok());
        assert_eq!(flat.level_depth(0, 1), 64);
    }

    /// The upload budget's per-texel width must match what the decoder actually allocates.
    #[test]
    fn storage_bytes_per_texel_matches_the_decoder() {
        let cases = [
            (
                TexFormat::Rgba8,
                0x1908u32,
                TexDataType::UnsignedByte,
                4usize,
            ),
            (TexFormat::Rgba8, 0x8D99, TexDataType::UnsignedByte, 16),
            (TexFormat::Rgba8, 0x1908, TexDataType::Float, 16),
            (TexFormat::Rgba32F, 0x1908, TexDataType::UnsignedByte, 16),
            (TexFormat::Rgba8Ui, 0x1908, TexDataType::UnsignedByte, 16),
        ];
        let bytes = vec![0u8; 64];
        for (internal, src_format, ty, want) in cases {
            assert_eq!(
                Texture::storage_bytes_per_texel(internal, src_format, ty),
                want
            );
            let mut tex = Texture::new(TextureTarget::Tex2D);
            tex.upload_2d_src(
                0,
                0,
                2,
                2,
                internal,
                src_format,
                ty,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("upload");
            assert_eq!(
                tex.level_bytes(0, 0) / 4,
                want,
                "decoder disagrees for {internal:?}"
            );
            assert_eq!(tex.is_float_or_int_level(0, 0), want == 16);
        }
    }

    /// `textureCubeLodEXT` must select and blend the requested mip levels.
    #[test]
    fn cube_lod_selects_level_zero_one_and_trilinear() {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            tex.upload_2d(
                face,
                0,
                4,
                4,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[255u8, 0, 0, 255].repeat(16)),
                UnpackParams::default(),
            )
            .expect("level 0");
            tex.upload_2d(
                face,
                1,
                2,
                2,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[0u8, 255, 0, 255].repeat(4)),
                UnpackParams::default(),
            )
            .expect("level 1");
        }
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let dir = |lod: f32| {
            let x = Lane16::splat_f32(0.0);
            let y = Lane16::splat_f32(0.0);
            let z = Lane16::splat_f32(1.0);
            let l = Lane16::splat_f32(lod);
            let mut out = [Lane16::zero(); 4];
            bound.sample_cube_lod_16(0, &x, &y, &z, &l, &Lane16::all_ones(), &mut out);
            [
                out[0].0[0].to_f32s()[0],
                out[1].0[0].to_f32s()[0],
                out[2].0[0].to_f32s()[0],
            ]
        };
        let level0 = dir(0.0);
        assert!(
            (level0[0] - 1.0).abs() < 1e-6 && level0[1].abs() < 1e-6,
            "{level0:?}"
        );
        let level1 = dir(1.0);
        assert!(
            level1[0].abs() < 1e-6 && (level1[1] - 1.0).abs() < 1e-6,
            "{level1:?}"
        );
        let half = dir(0.5);
        assert!(
            (half[0] - 0.5).abs() < 1e-6 && (half[1] - 0.5).abs() < 1e-6,
            "{half:?}"
        );
    }

    /// `sampler2DShadow` evaluates `D_ref op D_t` (ES 3.0 §3.8.14) and filters the results.
    #[test]
    fn shadow_compare_and_pcf_bilinear() {
        let depth_2x2 = |values: [f32; 4]| {
            let mut tex = Texture::new(TextureTarget::Tex2D);
            tex.upload_depth_f32(0, 0, 2, 2, &values).expect("depth");
            tex
        };
        let uniform = depth_2x2([0.5; 4]);
        let nearest = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            compare_mode: 0x884E,
            compare_func: 0x0203,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &uniform, nearest));
        // `ref_z <= depth` is lit; `ref_z > depth` is shadowed.
        assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.25), 1.0);
        assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.75), 0.0);
        assert_eq!(shadow_at(&bound, 0.75, 0.75, 0.25), 1.0);
        // GREATER compares the same two operands, so it inverts the LEQUAL result.
        let greater = SamplerState {
            compare_func: 0x0204,
            ..nearest
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &uniform, greater));
        assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.25), 0.0);
        assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.75), 1.0);
        // Half the 2x2 taps pass at `ref_z = 0.5`, so the bilinear PCF is 0.5.
        let split = depth_2x2([0.2, 0.8, 0.2, 0.8]);
        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..nearest
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &split, linear));
        let pcf = shadow_at(&bound, 0.5, 0.5, 0.5);
        assert!((pcf - 0.5).abs() < 1e-6, "2x2 PCF = {pcf}");
        // Three of four taps pass here, so GREATER turns 0.75 into 0.25.
        let asym = depth_2x2([0.2, 0.8, 0.8, 0.8]);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &asym, linear));
        let lequal = shadow_at(&bound, 0.5, 0.5, 0.5);
        assert!((lequal - 0.75).abs() < 1e-6, "LEQUAL PCF = {lequal}");
        let greater = SamplerState {
            compare_func: 0x0204,
            ..linear
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &asym, greater));
        let flipped = shadow_at(&bound, 0.5, 0.5, 0.5);
        assert!((flipped - 0.25).abs() < 1e-6, "GREATER PCF = {flipped}");
    }

    fn gradient_3d(width: u32, height: u32, depth: u32) -> Texture {
        let mut bytes = Vec::new();
        for z in 0..depth {
            for y in 0..height {
                for x in 0..width {
                    bytes.extend_from_slice(&[
                        (x * 37 + y * 11 + z * 5) as u8,
                        (x * 5 + y * 91 + z * 7) as u8,
                        (x * 173 + y * 29 + z * 13) as u8,
                        (x * 61 + y * 7 + z * 3 + 255) as u8,
                    ]);
                }
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex3D);
        tex.upload_3d(
            0,
            width,
            height,
            depth,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("3d upload");
        tex
    }

    /// Batched 3D RGBA8 sampling must match the per-lane reference across wraps and filters.
    #[test]
    fn sample_3d_16_fast_path_matches_per_lane_reference() {
        let us = [
            [-1.25f32, -0.0, 0.13, 0.5],
            [0.87, 1.0, 2.3, 0.0],
            [-0.7, 0.25, 1.0, 0.75],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.25, 0.5, 0.75, 0.125],
        ];
        let ws = [
            [0.37f32, 0.81, -0.5, 1.7],
            [0.0, 0.5, 1.0, 2.5],
            [-1.1, 0.2, 0.9, 0.4],
            [0.5, 0.25, 0.75, 0.125],
        ];
        let (u, v, w) = (lanes16(&us), lanes16(&vs), lanes16(&ws));
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        let mut fast_hits = 0usize;
        for (dw, dh, dd) in [(4u32, 4u32, 4u32), (5, 3, 2)] {
            let tex = gradient_3d(dw, dh, dd);
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for wrap_s in wraps {
                    for wrap_t in wraps {
                        for wrap_r in wraps {
                            let state = SamplerState {
                                min_filter: filter,
                                mag_filter: filter,
                                mip_filter: MipFilterMode::None,
                                wrap_s,
                                wrap_t,
                                wrap_r,
                                ..SamplerState::default()
                            };
                            let mut bound = BoundSamplers::new();
                            assert!(bound.bind(0, &tex, state));
                            let mut out = [Lane16::zero(); 4];
                            bound.sample_3d_16(0, &u, &v, &w, &Lane16::all_ones(), &mut out);
                            let mut fast = [Lane16::zero(); 4];
                            let fast_ok = sample_3d_batch_fast(
                                &tex, &state, &u, &v, &w, None, 0xF, &mut fast,
                            );
                            fast_hits += usize::from(fast_ok);
                            let mirror =
                                [wrap_s, wrap_t, wrap_r].contains(&WrapMode::MirroredRepeat);
                            let tol = if filter == FilterMode::Linear && mirror {
                                1e-5
                            } else {
                                0.0
                            };
                            for q in 0..4 {
                                for lane in 0..4 {
                                    let want = sample_3d_lane(
                                        &tex,
                                        &state,
                                        us[q][lane],
                                        vs[q][lane],
                                        ws[q][lane],
                                        0.0,
                                    );
                                    for c in 0..4 {
                                        let got = out[c].0[q].to_f32s()[lane];
                                        let case = format!(
                                            "{dw}x{dh}x{dd} {filter:?} {wrap_s:?} \
                                             {wrap_t:?} {wrap_r:?} q{q} l{lane} c{c}"
                                        );
                                        assert_close(got, want[c], tol, &case);
                                        if fast_ok {
                                            let got_fast = fast[c].0[q].to_f32s()[lane];
                                            assert_close(got_fast, want[c], tol, &case);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(fast_hits > 0, "3D fast path never selected");
    }

    /// Explicit 3D LODs cover single-level plans, mip blends and divergent lane levels.
    #[test]
    fn sample_3d_lod_16_matches_per_lane_reference_for_mips_and_edge_lods() {
        let mut tex = gradient_3d(4, 4, 4);
        tex.generate_mipmaps();
        let us = [
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.25, 0.75, 0.125],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.25, 0.5, 0.75, 0.125],
        ];
        let ws = [
            [0.37f32, 0.81, -0.5, 1.7],
            [0.0, 0.5, 1.0, 2.5],
            [-1.1, 0.2, 0.9, 0.4],
            [0.5, 0.25, 0.75, 0.125],
        ];
        let (u, v, w) = (lanes16(&us), lanes16(&vs), lanes16(&ws));
        let lods = [
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(1.5),
            Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 * 0.5)),
            Lane16::from_array(core::array::from_fn(|i| {
                if i % 4 == 0 {
                    f32::NAN
                } else {
                    1.2
                }
            })),
        ];
        for mip in [
            MipFilterMode::None,
            MipFilterMode::Nearest,
            MipFilterMode::Linear,
        ] {
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: mip,
                    wrap_s: WrapMode::MirroredRepeat,
                    wrap_t: WrapMode::ClampToEdge,
                    wrap_r: WrapMode::Repeat,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                for lod in &lods {
                    let mut out = [Lane16::zero(); 4];
                    bound.sample_3d_lod_16(0, &u, &v, &w, lod, &Lane16::all_ones(), &mut out);
                    for q in 0..4 {
                        for lane in 0..4 {
                            let want = sample_3d_lane(
                                &tex,
                                &state,
                                us[q][lane],
                                vs[q][lane],
                                ws[q][lane],
                                lod.0[q].to_f32s()[lane],
                            );
                            for c in 0..4 {
                                let got = out[c].0[q].to_f32s()[lane];
                                let tol = if filter == FilterMode::Linear {
                                    1e-5
                                } else {
                                    0.0
                                };
                                assert_close(
                                    got,
                                    want[c],
                                    tol,
                                    &format!("{mip:?} {filter:?} q{q} l{lane} c{c}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn gradient_array(width: u32, height: u32, layers: u32) -> Texture {
        let mut bytes = Vec::new();
        for z in 0..layers {
            for y in 0..height {
                for x in 0..width {
                    bytes.extend_from_slice(&[
                        (x * 37 + y * 11 + z * 5) as u8,
                        (x * 5 + y * 91 + z * 7) as u8,
                        (x * 173 + y * 29 + z * 13) as u8,
                        (x * 61 + y * 7 + z * 3 + 255) as u8,
                    ]);
                }
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2DArray);
        tex.upload_3d(
            0,
            width,
            height,
            layers,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("array upload");
        tex
    }

    /// Mixed-layer array batches take the batched RGBA8 path and match the scalar reference.
    #[test]
    fn sample_array_16_fast_path_matches_per_lane_reference() {
        let us = [
            [-1.25f32, -0.0, 0.13, 0.5],
            [0.87, 1.0, 2.3, 0.0],
            [-0.7, 0.25, 1.0, 0.75],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.25, 0.5, 0.75, 0.125],
        ];
        let layers = lanes16(&[
            [-1.0f32, 0.0, 1.5, 2.9],
            [f32::NAN, f32::INFINITY, 0.49, 1.51],
            [2.0, 0.5, 1.0, -3.0],
            [0.0, 1.0, 0.0, 1.0],
        ]);
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        let mut fast_hits = 0usize;
        for (aw, ah, al) in [(4u32, 4u32, 3u32), (5, 3, 2)] {
            let tex = gradient_array(aw, ah, al);
            assert_eq!(uniform_array_layer(&layers, 0xF, al), None);
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for wrap_s in wraps {
                    for wrap_t in wraps {
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        let mut out = [Lane16::zero(); 4];
                        bound.sample_2d_array_16(0, &u, &v, &layers, &Lane16::all_ones(), &mut out);
                        let (levels, _) = tex.level_window(0, &state).expect("window");
                        let mut fast = [Lane16::zero(); 4];
                        let fast_ok = sample_array_16_fast(
                            levels, &state, &u, &v, &layers, None, 0xF, &mut fast,
                        );
                        fast_hits += usize::from(fast_ok);
                        let mirror = [wrap_s, wrap_t].contains(&WrapMode::MirroredRepeat);
                        let tol = if filter == FilterMode::Linear && mirror {
                            1e-5
                        } else {
                            0.0
                        };
                        for q in 0..4 {
                            for lane in 0..4 {
                                let want = sample_array_lane(
                                    &tex,
                                    &state,
                                    us[q][lane],
                                    vs[q][lane],
                                    layers.0[q].to_f32s()[lane],
                                    0.0,
                                );
                                for c in 0..4 {
                                    let got = out[c].0[q].to_f32s()[lane];
                                    let case = format!(
                                        "{aw}x{ah}x{al} {filter:?} {wrap_s:?} \
                                         {wrap_t:?} q{q} l{lane} c{c}"
                                    );
                                    assert_close(got, want[c], tol, &case);
                                    if fast_ok {
                                        let got_fast = fast[c].0[q].to_f32s()[lane];
                                        assert_close(got_fast, want[c], tol, &case);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(fast_hits > 0, "array fast path never selected");
    }

    /// Array explicit LODs and sRGB levels keep parity with the per-lane reference.
    #[test]
    fn sample_array_lod_16_matches_per_lane_reference_for_mips_and_srgb() {
        let mut tex = gradient_array(4, 4, 3);
        tex.generate_mipmaps();
        let us = [
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.25, 0.75, 0.125],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.25, 0.5, 0.75, 0.125],
        ];
        let layers = lanes16(&[
            [-1.0f32, 0.0, 1.5, 2.9],
            [f32::NAN, f32::INFINITY, 0.49, 1.51],
            [2.0, 0.5, 1.0, -3.0],
            [0.0, 1.0, 0.0, 1.0],
        ]);
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let lods = [
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(1.5),
            Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 * 0.5)),
        ];
        for mip in [
            MipFilterMode::None,
            MipFilterMode::Nearest,
            MipFilterMode::Linear,
        ] {
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: mip,
                    wrap_s: WrapMode::Repeat,
                    wrap_t: WrapMode::ClampToEdge,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                for lod in &lods {
                    let mut out = [Lane16::zero(); 4];
                    bound.sample_2d_array_lod_16(
                        0,
                        &u,
                        &v,
                        &layers,
                        lod,
                        &Lane16::all_ones(),
                        &mut out,
                    );
                    for q in 0..4 {
                        for lane in 0..4 {
                            let want = sample_array_lane(
                                &tex,
                                &state,
                                us[q][lane],
                                vs[q][lane],
                                layers.0[q].to_f32s()[lane],
                                lod.0[q].to_f32s()[lane],
                            );
                            for c in 0..4 {
                                let got = out[c].0[q].to_f32s()[lane];
                                assert_close(
                                    got,
                                    want[c],
                                    0.0,
                                    &format!("{mip:?} {filter:?} q{q} l{lane} c{c}"),
                                );
                            }
                        }
                    }
                }
            }
        }
        let mut srgb = gradient_array(2, 2, 2);
        srgb.faces[0][0].format = TexFormat::Srgb8Alpha8;
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &srgb, state));
        let u2 = Lane16::splat_f32(0.25);
        let v2 = Lane16::splat_f32(0.75);
        let l2 = Lane16::splat_f32(1.0);
        let mut out = [Lane16::zero(); 4];
        bound.sample_2d_array_16(0, &u2, &v2, &l2, &Lane16::all_ones(), &mut out);
        let want = sample_array_lane(&srgb, &state, 0.25, 0.75, 1.0, 0.0);
        for c in 0..4 {
            assert_close(
                out[c].0[0].to_f32s()[0],
                want[c],
                0.0,
                &format!("srgb channel {c}"),
            );
        }
    }

    fn gradient_depth(width: u32, height: u32) -> Texture {
        let mut depths = Vec::new();
        for y in 0..height {
            for x in 0..width {
                depths.push(((x * 7 + y * 13) % 17) as f32 / 16.0);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_depth_f32(0, 0, width, height, &depths)
            .expect("depth");
        tex
    }

    /// Batched shadow sampling matches the per-lane reference for all formats and wraps.
    #[test]
    fn sample_2d_shadow_16_fast_path_matches_per_lane_reference() {
        let us = [
            [-1.25f32, -0.0, 0.13, 0.5],
            [0.87, 1.0, 2.3, 0.0],
            [-0.7, 0.25, 1.0, 0.75],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.25, 0.5, 0.75, 0.125],
        ];
        let refs = [
            [0.0f32, 0.25, 0.5, 0.75],
            [1.0, -1.0, 2.0, 0.3],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.6],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
            Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
            Lane4::all_ones(),
        ]);
        let (u, v, rz) = (lanes16(&us), lanes16(&vs), lanes16(&refs));
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        let funcs = [
            0x0200u32, 0x0201, 0x0202, 0x0203, 0x0204, 0x0205, 0x0206, 0x1234,
        ];
        let mut textures = Vec::new();
        for (w, h) in [(4u32, 4u32), (5, 3)] {
            textures.push(gradient_depth(w, h));
            let mut f32_tex = Texture::new(TextureTarget::Tex2D);
            let mut floats = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    let d = ((x * 7 + y * 13) % 17) as f32 / 16.0;
                    floats.extend_from_slice(&[d, 0.0, 0.0, 1.0]);
                }
            }
            f32_tex.upload_rgba32f(0, 0, w, h, &floats).expect("f32");
            textures.push(f32_tex);
            let mut u8_tex = Texture::new(TextureTarget::Tex2D);
            let mut bytes = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    let d = (((x * 7 + y * 13) % 17) * 255 / 16) as u8;
                    bytes.extend_from_slice(&[d, 0, 0, 255]);
                }
            }
            u8_tex
                .upload_2d(
                    0,
                    0,
                    w,
                    h,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    UnpackParams::default(),
                )
                .expect("u8");
            textures.push(u8_tex);
        }
        for tex in &textures {
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for wrap_s in wraps {
                    for wrap_t in wraps {
                        let mirror = [wrap_s, wrap_t].contains(&WrapMode::MirroredRepeat);
                        let tol = if filter == FilterMode::Linear && mirror {
                            1e-5
                        } else {
                            0.0
                        };
                        for &func in &funcs {
                            let state = SamplerState {
                                min_filter: filter,
                                mag_filter: filter,
                                mip_filter: MipFilterMode::None,
                                wrap_s,
                                wrap_t,
                                compare_mode: 0x884E,
                                compare_func: func,
                                ..SamplerState::default()
                            };
                            let mut bound = BoundSamplers::new();
                            assert!(bound.bind(0, tex, state));
                            let out = bound.sample_2d_shadow_16(0, &u, &v, &rz, &active);
                            let got = out.to_array();
                            for q in 0..4 {
                                for lane in 0..4 {
                                    let is_active = lane_f32(active.0[q], lane) != 0.0;
                                    let want = if is_active {
                                        sample_shadow_lane(
                                            tex,
                                            &state,
                                            lane_f32(u.0[q], lane).to_bits(),
                                            lane_f32(v.0[q], lane).to_bits(),
                                            lane_f32(rz.0[q], lane).to_bits(),
                                        )
                                    } else {
                                        0.0
                                    };
                                    let idx = q * 4 + lane;
                                    assert_close(
                                        got[idx],
                                        want,
                                        tol,
                                        &format!(
                                            "{filter:?} {wrap_s:?} {wrap_t:?} {func:#x} \
                                             q{q} l{lane}"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Truncated float and byte texels read as zero like the scalar shadow reference.
    #[test]
    fn sample_2d_shadow_16_truncated_sources_match_scalar() {
        for (format, data) in [
            (
                TexFormat::Rgba32F,
                TexelData::F32(vec![0.25, 0.75, 0.5, 1.0, 0.1]),
            ),
            (TexFormat::Rgba8, TexelData::U8(vec![64, 128, 192, 255, 32])),
        ] {
            let mut tex = Texture::new(TextureTarget::Tex2D);
            tex.faces[0].push(MipLevel {
                width: 2,
                height: 2,
                depth: 1,
                format,
                data,
            });
            let state = SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                compare_mode: 0x884E,
                compare_func: 0x0203,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let u = lanes16(&[[0.25, 0.75, 0.25, 0.75]; 4]);
            let v = lanes16(&[[0.25, 0.25, 0.75, 0.75]; 4]);
            let rz = Lane16::splat_f32(0.5);
            let active = Lane16::all_ones();
            let out = bound
                .sample_2d_shadow_16(0, &u, &v, &rz, &active)
                .to_array();
            for q in 0..4 {
                for lane in 0..4 {
                    let want = sample_shadow_lane(
                        &tex,
                        &state,
                        lane_f32(u.0[q], lane).to_bits(),
                        lane_f32(v.0[q], lane).to_bits(),
                        0.5f32.to_bits(),
                    );
                    assert_eq!(
                        out[q * 4 + lane].to_bits(),
                        want.to_bits(),
                        "{format:?} q{q} l{lane}"
                    );
                }
            }
        }
    }

    /// Tight clamp depth shadow kernel matches scalar at edges, out-of-range coordinates,
    /// partial active masks, and special reference depths for both compares and filters.
    #[test]
    fn sample_2d_shadow_depth_clamp_fast_path_matches_scalar_at_edges() {
        let us = [
            [-0.25f32, 0.0, 0.999, 1.0],
            [1.25, 0.5, -1.5, 2.0],
            [0.5, 0.0, 0.25, 0.75],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.125],
        ];
        let vs = [
            [0.0f32, 0.999, 1.0, -0.25],
            [0.25, 1.25, 0.5, -1.0],
            [1.0, 0.0, 0.75, 0.25],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let refs = [
            [0.0f32, 0.25, 0.5, 0.75],
            [1.0, -0.0, 1.5, -0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.125],
            [0.5, 0.25, 0.75, 0.0],
        ];
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
            Lane4::zero(),
            Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
        ]);
        let (u, v, rz) = (lanes16(&us), lanes16(&vs), lanes16(&refs));
        for (w, h) in [(8u32, 8u32), (5, 3)] {
            let mut tex = Texture::new(TextureTarget::Tex2D);
            let depths: Vec<f32> = (0..(w * h) as usize)
                .map(|i| ((i * 7) % 17) as f32 / 16.0)
                .collect();
            tex.upload_depth_f32(0, 0, w, h, &depths)
                .expect("depth level");
            for filter in [FilterMode::Nearest, FilterMode::Linear] {
                for func in [0x0201u32, 0x0203] {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: MipFilterMode::None,
                        wrap_s: WrapMode::ClampToEdge,
                        wrap_t: WrapMode::ClampToEdge,
                        compare_mode: 0x884E,
                        compare_func: func,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    let got = bound
                        .sample_2d_shadow_16(0, &u, &v, &rz, &active)
                        .to_array();
                    for q in 0..4 {
                        for l in 0..4 {
                            let is_active = lane_f32(active.0[q], l) != 0.0;
                            let want = if is_active {
                                sample_shadow_lane(
                                    &tex,
                                    &state,
                                    lane_f32(u.0[q], l).to_bits(),
                                    lane_f32(v.0[q], l).to_bits(),
                                    lane_f32(rz.0[q], l).to_bits(),
                                )
                            } else {
                                0.0
                            };
                            assert_eq!(
                                got[q * 4 + l].to_bits(),
                                want.to_bits(),
                                "{w}x{h} {filter:?} {func:#x} q{q} l{l}"
                            );
                        }
                    }
                }
            }
            // Negative control: a non-clamp wrap keeps the generic path and matches scalar.
            let state = SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                compare_mode: 0x884E,
                compare_func: 0x0203,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let got = bound
                .sample_2d_shadow_16(0, &u, &v, &rz, &active)
                .to_array();
            for q in 0..4 {
                for l in 0..4 {
                    let is_active = lane_f32(active.0[q], l) != 0.0;
                    let want = if is_active {
                        sample_shadow_lane(
                            &tex,
                            &state,
                            lane_f32(u.0[q], l).to_bits(),
                            lane_f32(v.0[q], l).to_bits(),
                            lane_f32(rz.0[q], l).to_bits(),
                        )
                    } else {
                        0.0
                    };
                    assert_eq!(
                        got[q * 4 + l].to_bits(),
                        want.to_bits(),
                        "repeat {w}x{h} q{q} l{l}"
                    );
                }
            }
        }
    }

    /// A single layer for the whole batch takes the 16-wide kernel and must match the per-lane
    /// `sample_array_lane` reference, including when the lanes disagree on the layer.
    #[test]
    fn array_same_layer_batch_matches_the_per_lane_reference() {
        let mut tex = Texture::new(TextureTarget::Tex2DArray);
        // 5x3, three layers, NPOT so the row-major gather is the one under test.
        let mut data = Vec::new();
        for layer in 0..3u32 {
            for y in 0..3u32 {
                for x in 0..5u32 {
                    data.extend_from_slice(&[
                        (x * 37 + y * 11 + layer * 5) as u8,
                        (x * 5 + y * 91 + layer) as u8,
                        (x * 173 + y * 29) as u8,
                        255,
                    ]);
                }
            }
        }
        tex.upload_3d(
            0,
            5,
            3,
            3,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&data),
            UnpackParams::default(),
        )
        .expect("array upload");
        let us = [-1.25f32, 0.0, 0.5, 1.0];
        let vs = [0.0f32, 0.25, 0.75, 1.0];
        let uq: [[f32; 4]; 4] = core::array::from_fn(|q| [us[q]; 4]);
        let vq: [[f32; 4]; 4] = core::array::from_fn(|q| [vs[q]; 4]);
        let (u, v) = (lanes16(&uq), lanes16(&vq));
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            let tol = if filter == FilterMode::Linear {
                FIXED_STEP
            } else {
                0.0
            };
            for wrap_s in wraps {
                for wrap_t in wraps {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: MipFilterMode::None,
                        wrap_s,
                        wrap_t,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    // One layer for all 16 lanes, and a second batch that mixes layers per lane.
                    let batches = [
                        Lane16::splat_f32(1.0),
                        Lane16::from_array(core::array::from_fn(|i| (i % 3) as f32)),
                    ];
                    for layers in batches {
                        let mut out = [Lane16::zero(); 4];
                        bound.sample_2d_array_16(0, &u, &v, &layers, &Lane16::all_ones(), &mut out);
                        for q in 0..4 {
                            for lane in 0..4 {
                                let layer = layers.0[q].to_f32s()[lane];
                                let want =
                                    sample_array_lane(&tex, &state, us[q], vs[q], layer, 0.0);
                                for c in 0..4 {
                                    assert_close(
                                        out[c].0[q].to_f32s()[lane],
                                        want[c],
                                        tol,
                                        &format!(
                                            "{filter:?} {wrap_s:?} {wrap_t:?} q{q} l{lane} c{c}"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Explicit-LOD cube batches match the per-lane scalar sampler bit for bit for RGBA16F
    /// across all six faces, integer and fractional LODs, and cross-face quads.
    #[test]
    fn cube_lod_16_f16_matches_scalar_bit_exact_across_faces_and_lods() {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6u32 {
            for (level, size) in [(0usize, 4u32), (1, 2), (2, 1)] {
                let mut bytes = Vec::new();
                for y in 0..size {
                    for x in 0..size {
                        let rgba = [
                            (x as f32 + face as f32 * 0.25 + level as f32) * 0.125 - 0.5,
                            (y as f32 - face as f32 * 0.125) * 0.25,
                            ((x + y + face + level as u32) % 4) as f32 * 0.25 - 0.375,
                            if (x + y + face) % 3 == 0 { 0.0 } else { 1.0 },
                        ];
                        for h in rgba.map(f32_to_f16) {
                            bytes.extend_from_slice(&h.to_le_bytes());
                        }
                    }
                }
                tex.upload_2d(
                    face as usize,
                    level,
                    size,
                    size,
                    TexFormat::Rgba16F,
                    TexDataType::HalfFloat,
                    Some(&bytes),
                    UnpackParams::default(),
                )
                .expect("cube f16 upload");
            }
        }
        let dirs: [[[f32; 3]; 4]; 4] = [
            [
                [1.0, 0.1, -0.2],
                [1.0, 0.3, 0.1],
                [1.0, -0.2, 0.25],
                [1.0, -0.35, -0.15],
            ],
            [
                [0.2, 1.0, 0.3],
                [-0.15, 1.0, -0.25],
                [0.35, 1.0, 0.1],
                [-0.3, 1.0, -0.4],
            ],
            [
                [-0.2, 0.15, 1.0],
                [0.3, -0.25, 1.0],
                [-0.4, -0.1, 1.0],
                [0.1, 0.35, 1.0],
            ],
            [
                [-1.0, 0.2, 0.3],
                [0.1, -1.0, 0.2],
                [0.2, 0.3, -1.0],
                [1.0, 0.1, -0.2],
            ],
        ];
        let xq: [[f32; 4]; 4] = core::array::from_fn(|q| core::array::from_fn(|l| dirs[q][l][0]));
        let yq: [[f32; 4]; 4] = core::array::from_fn(|q| core::array::from_fn(|l| dirs[q][l][1]));
        let zq: [[f32; 4]; 4] = core::array::from_fn(|q| core::array::from_fn(|l| dirs[q][l][2]));
        let (x, y, z) = (lanes16(&xq), lanes16(&yq), lanes16(&zq));
        for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
            for mip in [
                MipFilterMode::None,
                MipFilterMode::Nearest,
                MipFilterMode::Linear,
            ] {
                for filter in [FilterMode::Linear, FilterMode::Nearest] {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: mip,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    for lod in [0.0f32, 0.5, 1.0, 1.25, 2.0, 3.0] {
                        let l = Lane16::splat_f32(lod);
                        let mut out = [Lane16::zero(); 4];
                        bound.sample_cube_lod_16(0, &x, &y, &z, &l, &Lane16::all_ones(), &mut out);
                        for q in 0..4 {
                            let want = tex.sample_cube_lod(&state, x.0[q], y.0[q], z.0[q], l.0[q]);
                            for c in 0..4 {
                                for lane in 0..4 {
                                    assert_eq!(
                                        out[c].0[q].to_f32s()[lane].to_bits(),
                                        want[c].to_f32s()[lane].to_bits(),
                                        "{wrap:?} {mip:?} {filter:?} lod {lod} q{q} c{c} l{lane}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Same-face cube quads at an explicit LOD take the 16-wide kernel; the per-lane
    /// `sample_cube_lod` reference must agree within one fixed-point step.
    #[test]
    fn cube_lod_same_face_matches_the_per_lane_sampler() {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            let bytes: Vec<u8> = (0..9)
                .flat_map(|i| {
                    let face = face as u32;
                    [
                        (i * 7 + face * 3) as u8,
                        (i * 11) as u8,
                        (i * 5 + face) as u8,
                        255,
                    ]
                })
                .collect();
            tex.upload_2d(
                face,
                0,
                3,
                3,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("face level 0");
            tex.upload_2d(
                face,
                1,
                1,
                1,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[10u8, 20, 30, 255]),
                UnpackParams::default(),
            )
            .expect("face level 1");
        }
        // Four directions that all land on +Z, so the quad stays on one face.
        let dirs = [
            [0.05f32, 0.05, 1.0],
            [0.1, -0.05, 1.0],
            [-0.1, 0.1, 1.0],
            [0.0, -0.1, 1.0],
        ];
        let xq: [[f32; 4]; 4] = core::array::from_fn(|q| [dirs[q][0]; 4]);
        let yq: [[f32; 4]; 4] = core::array::from_fn(|q| [dirs[q][1]; 4]);
        let zq: [[f32; 4]; 4] = core::array::from_fn(|q| [dirs[q][2]; 4]);
        let (x, y, z) = (lanes16(&xq), lanes16(&yq), lanes16(&zq));
        for mip in [
            MipFilterMode::None,
            MipFilterMode::Nearest,
            MipFilterMode::Linear,
        ] {
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: mip,
                    wrap_s: WrapMode::ClampToEdge,
                    wrap_t: WrapMode::ClampToEdge,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let tol = if filter == FilterMode::Linear {
                    FIXED_STEP
                } else {
                    0.0
                };
                for lod in [0.0f32, 0.5, 1.0, 3.0] {
                    let l = Lane16::splat_f32(lod);
                    let mut out = [Lane16::zero(); 4];
                    bound.sample_cube_lod_16(0, &x, &y, &z, &l, &Lane16::all_ones(), &mut out);
                    for (q, d) in dirs.iter().enumerate() {
                        let want = tex.sample_cube_lod(
                            &state,
                            Lane4::splat_f32(d[0]),
                            Lane4::splat_f32(d[1]),
                            Lane4::splat_f32(d[2]),
                            Lane4::splat_f32(lod),
                        );
                        for c in 0..4 {
                            for lane in 0..4 {
                                assert_close(
                                    out[c].0[q].to_f32s()[lane],
                                    want[c].to_f32s()[lane],
                                    tol,
                                    &format!("{mip:?} {filter:?} lod {lod} q{q} c{c} l{lane}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// A plain top-down `RGBA` upload is one contiguous copy and must match the decoder,
    /// while every `UNPACK` transform still runs through the general path.
    #[test]
    fn direct_rgba_upload_matches_the_decoder_and_keeps_unpack_transforms() {
        let bytes: Vec<u8> = (0..16u32 * 4).map(|i| (i * 7) as u8).collect();
        let mut direct = Texture::new(TextureTarget::Tex2D);
        direct
            .upload_2d_src(
                0,
                0,
                4,
                4,
                TexFormat::Rgba8,
                0x1908,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("direct upload");
        assert_eq!(direct.copy_rgba8(0, 0).expect("level 0").2, bytes);
        // Negative control: `flip_y` still reverses the rows.
        let mut flipped = Texture::new(TextureTarget::Tex2D);
        flipped
            .upload_2d_src(
                0,
                0,
                4,
                4,
                TexFormat::Rgba8,
                0x1908,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams {
                    flip_y: true,
                    ..UnpackParams::default()
                },
            )
            .expect("flipped upload");
        let want: Vec<u8> = (0..4)
            .rev()
            .flat_map(|row| bytes[row * 16..row * 16 + 16].to_vec())
            .collect();
        assert_eq!(flipped.copy_rgba8(0, 0).expect("level 0").2, want);
        // Negative control: a padded row stride still decodes row by row.
        let mut padded = Vec::new();
        for row in 0..3usize {
            padded.extend_from_slice(&bytes[row * 16..row * 16 + 12]);
            padded.extend_from_slice(&[0u8; 4]);
        }
        let mut wide = Texture::new(TextureTarget::Tex2D);
        wide.upload_2d_src(
            0,
            0,
            3,
            3,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&padded),
            UnpackParams {
                alignment: 8,
                ..UnpackParams::default()
            },
        )
        .expect("padded upload");
        let got = wide.copy_rgba8(0, 0).expect("level 0").2;
        let want: Vec<u8> = (0..3)
            .flat_map(|row| bytes[row * 16..row * 16 + 12].to_vec())
            .collect();
        assert_eq!(got, want, "padded rows decode to the same texels");
        // A short buffer is rejected before any level is installed.
        let mut short = Texture::new(TextureTarget::Tex2D);
        assert_eq!(
            short.upload_2d_src(
                0,
                0,
                4,
                4,
                TexFormat::Rgba8,
                0x1908,
                TexDataType::UnsignedByte,
                Some(&bytes[..60]),
                UnpackParams::default(),
            ),
            Err(0x0501)
        );
        assert!(!short.has_level(0, 0));
        // `RGBA32F` keeps its bits through the same contiguous path.
        let mut floats = Vec::new();
        for i in 0..4u32 {
            for c in 0..4u32 {
                floats.extend_from_slice(&((i * 4 + c) as f32 * 0.25).to_le_bytes());
            }
        }
        let mut ftex = Texture::new(TextureTarget::Tex2D);
        ftex.upload_2d_src(
            0,
            0,
            2,
            2,
            TexFormat::Rgba32F,
            0x1908,
            TexDataType::Float,
            Some(&floats),
            UnpackParams::default(),
        )
        .expect("float upload");
        let mut out = [0.0f32; 16];
        assert!(ftex.copy_level_rgba32f(0, 0, &mut out));
        for (i, slot) in out.iter().enumerate() {
            assert_eq!(
                slot.to_bits(),
                (i as f32 * 0.25).to_bits(),
                "float texel {i}"
            );
        }
    }

    /// `texelFetch` batches `RGBA32F` levels with no normalization and the same zero fill.
    #[test]
    fn texel_fetch_2d_16_batches_float_levels() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        let mut bytes = Vec::new();
        for i in 0..6u32 {
            for c in 0..4u32 {
                bytes.extend_from_slice(&((i * 4 + c) as f32 + 0.5).to_le_bytes());
            }
        }
        tex.upload_2d_src(
            0,
            0,
            3,
            2,
            TexFormat::Rgba32F,
            0x1908,
            TexDataType::Float,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("float upload");
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, SamplerState::default()));
        let xs = [
            [-1.0f32, 0.0, 2.0, 3.0],
            [1.0, 2.0, 0.0, 1.0],
            [0.0, 2.0, 1.0, 3.0],
            [1.0, 0.0, 2.0, 1.0],
        ];
        let ys = [
            [0.0f32, 1.0, 0.0, 1.0],
            [1.0, 0.0, 2.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [2.0, 0.0, 1.0, 1.0],
        ];
        let x = lanes16(&xs);
        let y = lanes16(&ys);
        let mut out = [Lane16::zero(); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &Lane16::all_ones(), &mut out);
        for q in 0..4 {
            for lane in 0..4 {
                let (ix, iy) = (xs[q][lane], ys[q][lane]);
                let want = if (0.0..3.0).contains(&ix) && (0.0..2.0).contains(&iy) {
                    let index = iy as usize * 3 + ix as usize;
                    index as f32 * 4.0 + 0.5
                } else {
                    0.0
                };
                assert_eq!(
                    out[0].0[q].to_f32s()[lane],
                    want,
                    "q{q} l{lane} ({ix}, {iy})"
                );
            }
        }
        // Negative control: the U8 path normalizes, this one keeps the raw float.
        assert!(out[0].0[0].to_f32s()[1] > 1.0);
    }

    /// RGBA32F `texelFetch` batches and 4-lane fetches stay bit-exact in bounds and zero
    /// outside `0..w x 0..h`, including negative, over-width, over-height and partial masks.
    #[test]
    fn texel_fetch_2d_rgba32f_bit_exact_with_out_of_bounds_and_partial_masks() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        let mut floats = Vec::new();
        for i in 0..6u32 {
            floats.extend_from_slice(&[
                i as f32 + 0.125,
                -(i as f32) * 0.5,
                -0.0,
                f32::from_bits(0x7fc0_0000 | i),
            ]);
        }
        tex.faces[0].push(MipLevel {
            width: 3,
            height: 2,
            depth: 1,
            format: TexFormat::Rgba32F,
            data: TexelData::F32(floats.clone()),
        });
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, SamplerState::default()));
        let xs = [
            [-1.0f32, 0.0, 2.0, 3.0],
            [1.0, 2.0, 0.0, 1.0],
            [0.0, 2.0, 1.0, 3.0],
            [1.0, 0.0, 2.0, 1.0],
        ];
        let ys = [
            [0.0f32, 1.0, 0.0, 1.0],
            [1.0, 0.0, 2.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [2.0, 0.0, 1.0, 1.0],
        ];
        let (x, y) = (lanes16(&xs), lanes16(&ys));
        let active = Lane16::from_array(core::array::from_fn(|i| {
            if i < 4 || (8..12).contains(&i) {
                1.0
            } else {
                0.0
            }
        }))
        .gt(Lane16::zero());
        let mut out = [Lane16::splat_f32(7.0); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &active, &mut out);
        let expected = |ix: f32, iy: f32, c: usize| -> f32 {
            if ix >= 0.0 && ix < 3.0 && iy >= 0.0 && iy < 2.0 {
                floats[(iy as usize * 3 + ix as usize) * 4 + c]
            } else {
                0.0
            }
        };
        for q in 0..4 {
            let on = q == 0 || q == 2;
            for lane in 0..4 {
                for c in 0..4 {
                    let want = if on {
                        expected(xs[q][lane], ys[q][lane], c)
                    } else {
                        0.0
                    };
                    assert_eq!(
                        out[c].0[q].to_f32s()[lane].to_bits(),
                        want.to_bits(),
                        "batch q{q} l{lane} c{c}"
                    );
                }
            }
        }
        for q in 0..4 {
            let xq = Lane4::from_f32s(xs[q][0], xs[q][1], xs[q][2], xs[q][3]);
            let yq = Lane4::from_f32s(ys[q][0], ys[q][1], ys[q][2], ys[q][3]);
            let got = tex.texel_fetch_2d(xq, yq, Lane4::zero());
            for c in 0..4 {
                for lane in 0..4 {
                    let want = expected(xs[q][lane], ys[q][lane], c);
                    assert_eq!(
                        got[c].to_f32s()[lane].to_bits(),
                        want.to_bits(),
                        "lane4 q{q} l{lane} c{c}"
                    );
                }
            }
        }
    }

    /// 2D-array layers are selected independently and mip each layer on its own.
    #[test]
    fn tex_2d_array_layer_selection_and_mipmaps() {
        let mut tex = Texture::new(TextureTarget::Tex2DArray);
        let mut data = [255u8, 0, 0, 255].repeat(4);
        data.extend([0u8, 255, 0, 255].repeat(4));
        tex.upload_3d(
            0,
            2,
            2,
            2,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&data),
            UnpackParams::default(),
        )
        .expect("array upload");
        assert_eq!(tex.level_depth(0, 0), 2);
        let state = nearest_state(WrapMode::ClampToEdge);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let u = Lane16::splat_f32(0.5);
        let v = Lane16::splat_f32(0.5);
        for (layer, want) in [(0.0f32, [255u8, 0, 0, 255]), (1.0, [0, 255, 0, 255])] {
            let layer = Lane16::splat_f32(layer);
            let mut out = [Lane16::zero(); 4];
            bound.sample_2d_array_16(0, &u, &v, &layer, &Lane16::all_ones(), &mut out);
            let got = [
                out[0].0[0].to_f32s()[0],
                out[1].0[0].to_f32s()[0],
                out[2].0[0].to_f32s()[0],
                out[3].0[0].to_f32s()[0],
            ];
            assert_texel(got, want);
        }
        tex.generate_mipmaps();
        assert_eq!(tex.level_dims(0, 1), Some((1, 1)));
        assert_eq!(tex.level_depth(0, 1), 2);
        let mut out = [0u8; 4];
        assert!(tex.copy_layer_rgba8_flipped(1, 1, &mut out));
        assert_eq!(out, [0, 255, 0, 255], "each layer keeps its own color");
    }

    /// 3D sampling interpolates across `z` when the filter is `LINEAR`.
    #[test]
    fn tex_3d_trilinear_z_interpolation() {
        let mut tex = Texture::new(TextureTarget::Tex3D);
        tex.upload_3d(
            0,
            1,
            1,
            2,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&[0, 0, 0, 255, 255, 255, 255, 255]),
            UnpackParams::default(),
        )
        .expect("3d upload");
        assert_eq!(tex.level_depth(0, 0), 2);
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            wrap_r: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        assert_eq!(bound.texture_size_3d(0, 0), (1, 1, 2));
        let u = Lane16::splat_f32(0.5);
        let v = Lane16::splat_f32(0.5);
        let w = Lane16::splat_f32(0.5);
        let mut out = [Lane16::zero(); 4];
        bound.sample_3d_16(0, &u, &v, &w, &Lane16::all_ones(), &mut out);
        assert!((out[0].0[0].to_f32s()[0] - 0.5).abs() < 1e-6);
        // Negative control: the nearest filter picks one plane, not the midpoint.
        let nearest = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            ..state
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, nearest));
        let mut out = [Lane16::zero(); 4];
        bound.sample_3d_16(0, &u, &v, &w, &Lane16::all_ones(), &mut out);
        let r = out[0].0[0].to_f32s()[0];
        assert!(r == 0.0 || r == 1.0, "nearest z = {r}");
    }

    /// `DEPTH_STENCIL`/`UNSIGNED_INT_24_8` uploads decode the packed 24:8 word.
    #[test]
    fn depth24_stencil8_upload_decodes_depth() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        let packed = ((0x80_0000u32) << 8) | 0xAB;
        tex.upload_2d_src(
            0,
            0,
            1,
            1,
            TexFormat::Depth24Stencil8,
            0x84F9,
            TexDataType::UnsignedInt248,
            Some(&packed.to_le_bytes()),
            UnpackParams::default(),
        )
        .expect("depth stencil upload");
        assert_eq!(tex.level_is_float(0, 0), Some(true));
        let mut out = [0.0f32; 1];
        assert!(tex.copy_level_depth_f32(0, 0, &mut out));
        assert!((out[0] - 0.5).abs() < 1e-6, "depth = {}", out[0]);
        assert!(TexFormat::Depth24Stencil8.is_depth());
    }

    /// Integer formats keep raw values and out-of-range fetches read zero.
    #[test]
    fn r32i_and_rgba8ui_texel_fetch_are_exact() {
        let mut signed = Texture::new(TextureTarget::Tex2D);
        signed
            .upload_2d_src(
                0,
                0,
                1,
                1,
                TexFormat::R32I,
                0x8D94,
                TexDataType::Int,
                Some(&(-7i32).to_le_bytes()),
                UnpackParams::default(),
            )
            .expect("R32I upload");
        assert!(TexFormat::R32I.is_integer());
        let fetch = signed.texel_fetch_2d(Lane4::zero(), Lane4::zero(), Lane4::zero());
        assert_eq!(fetch[0].to_f32s()[0], -7.0);
        assert_eq!(fetch[1].to_f32s()[0], 0.0);
        assert_eq!(fetch[3].to_f32s()[0], 1.0);
        let oob = signed.texel_fetch_2d(Lane4::splat_f32(4.0), Lane4::zero(), Lane4::zero());
        assert_eq!(oob[0].to_f32s()[0], 0.0);

        let mut unsigned = Texture::new(TextureTarget::Tex2D);
        unsigned
            .upload_2d_src(
                0,
                0,
                1,
                1,
                TexFormat::Rgba8Ui,
                0x8D99,
                TexDataType::UnsignedByte,
                Some(&[10, 20, 30, 40]),
                UnpackParams::default(),
            )
            .expect("RGBA8UI upload");
        let fetch = unsigned.texel_fetch_2d(Lane4::zero(), Lane4::zero(), Lane4::zero());
        assert_eq!(
            [
                fetch[0].to_f32s()[0],
                fetch[1].to_f32s()[0],
                fetch[2].to_f32s()[0],
                fetch[3].to_f32s()[0],
            ],
            [10.0, 20.0, 30.0, 40.0]
        );
    }

    /// `UNPACK_SKIP_IMAGES` skips whole source images, not rows.
    #[test]
    fn upload_3d_respects_skip_images_and_image_height() {
        let mut tex = Texture::new(TextureTarget::Tex3D);
        let data: Vec<u8> = (0..4u8).flat_map(|v| [v, v, v, 255]).collect();
        let unpack = UnpackParams {
            alignment: 1,
            image_height: 1,
            skip_images: 1,
            ..UnpackParams::default()
        };
        tex.upload_3d(
            0,
            1,
            1,
            2,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&data),
            unpack,
        )
        .expect("skipped 3d upload");
        let mut first = [0u8; 4];
        let mut second = [0u8; 4];
        assert!(tex.copy_layer_rgba8_flipped(0, 0, &mut first));
        assert!(tex.copy_layer_rgba8_flipped(0, 1, &mut second));
        assert_eq!(first, [1, 1, 1, 255]);
        assert_eq!(second, [2, 2, 2, 255]);
    }

    /// Uploading one flipped layer round-trips and leaves the other layers untouched.
    #[test]
    fn layer_flipped_upload_and_copy_round_trip() {
        let plane = plane_rgba8(2, 2);
        let mut tex = Texture::new(TextureTarget::Tex2DArray);
        tex.upload_layer_rgba8_flipped(0, 1, 2, 2, &plane);
        assert_eq!(tex.level_depth(0, 0), 2);
        let mut back = vec![0u8; plane.len()];
        assert!(tex.copy_layer_rgba8_flipped(0, 1, &mut back));
        assert_eq!(back, plane);
        let mut layer0 = vec![7u8; plane.len()];
        assert!(tex.copy_layer_rgba8_flipped(0, 0, &mut layer0));
        assert!(layer0.iter().all(|b| *b == 0), "untouched layer stays zero");
        // A short destination and an out-of-range layer fail without touching the buffer.
        let mut short = vec![9u8; plane.len() - 1];
        assert!(!tex.copy_layer_rgba8_flipped(0, 1, &mut short));
        assert!(short.iter().all(|b| *b == 9));
        assert!(!tex.copy_layer_rgba8_flipped(0, 2, &mut back));
    }

    /// `texelFetch` batches share loads for row/column reductions and stay bit-exact for NaN,
    /// infinities, negative fractions and out-of-range lanes on both U8 and F32 levels.
    #[test]
    fn texel_fetch_2d_16_shares_row_loads_and_matches_nan_and_inf_lanes() {
        let mut f32_tex = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut f32_tex, 8, 8);
        let u8_tex = gradient(8, 8);
        // A uniform quad, a shared row pair, a shared texel, and the edge coordinate forms.
        let xs = [
            [3.0f32, 3.0, 3.0, 3.0],
            [2.0, 2.0, 5.0, 5.0],
            [0.0, -1.0, -1.0, 0.0],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5],
        ];
        let ys = [
            [4.0f32, 4.0, 4.0, 4.0],
            [1.0, 1.0, 6.0, 6.0],
            [0.0, -1.0, -1.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        // Huge, fractional and edge coordinates, plus another in-range row share.
        let xs2 = [
            [7.0f32, 7.0, 7.0, 7.0],
            [1.5, 1.5, 6.999, -0.0],
            [8.0, 0.0, 3.0, 7.0],
            [3.0e9, -3.0e9, f32::MAX, f32::MIN],
        ];
        let ys2 = [
            [7.0f32, 7.0, 7.0, 7.0],
            [2.5, 2.5, 6.999, -0.0],
            [0.0, 8.0, 0.0, 8.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        let zero = Lane16::zero();
        for tex in [&u8_tex, &f32_tex] {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, tex, SamplerState::default()));
            for (xs, ys) in [(&xs, &ys), (&xs2, &ys2)] {
                let (x, y) = (lanes16(xs), lanes16(ys));
                let mut out = [Lane16::splat_f32(9.0); 4];
                bound.texel_fetch_2d_16(0, &x, &y, &zero, &Lane16::all_ones(), &mut out);
                for q in 0..4 {
                    let want = tex.texel_fetch_2d(x.0[q], y.0[q], Lane4::zero());
                    for (c, channel) in want.iter().enumerate() {
                        assert_eq!(out[c].0[q].to_bits(), channel.to_bits(), "{xs:?} q{q} c{c}");
                    }
                }
            }
            // Negative control: an out-of-range lane sharing texel 0 with an in-range lane
            // is still zeroed by the mask, so a shared load cannot leak its neighbour.
            let x = lanes16(&[[0.0f32, -1.0, -1.0, 0.0]; 4]);
            let y = lanes16(&[[0.0f32, -1.0, -1.0, 0.0]; 4]);
            let mut out = [Lane16::zero(); 4];
            bound.texel_fetch_2d_16(0, &x, &y, &zero, &Lane16::all_ones(), &mut out);
            let want = tex.texel_fetch_2d(x.0[0], y.0[0], Lane4::zero());
            for (c, channel) in want.iter().enumerate() {
                assert_eq!(
                    out[c].0[0].to_bits(),
                    channel.to_bits(),
                    "shared texel 0 c{c}"
                );
            }
            assert_eq!(
                out[0].0[0].to_f32s()[1],
                0.0,
                "out-of-range lane stays zero"
            );
        }
    }

    /// Single-level RGBA32F batches stay bit-exact to the scalar sampler on POT and NPOT sizes.
    #[test]
    fn sample_f32_level_4quads_matches_scalar_for_pot_and_npot_levels() {
        let us = [
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let (u, v) = (lanes16(&us), lanes16(&vs));
        for (w, h) in [(8u32, 8u32), (5, 3), (7, 2)] {
            let mut tex = Texture::new(TextureTarget::Tex2D);
            push_float_level(&mut tex, w, h);
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for wrap in [
                    WrapMode::Repeat,
                    WrapMode::ClampToEdge,
                    WrapMode::MirroredRepeat,
                ] {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: MipFilterMode::None,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    let mut batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                    let level = &tex.faces[0][0];
                    let tol = if wrap == WrapMode::MirroredRepeat {
                        1e-5
                    } else {
                        0.0
                    };
                    for q in 0..4 {
                        for l in 0..4 {
                            let want = sample_level(level, us[q][l], vs[q][l], filter, wrap, wrap);
                            for (c, &value) in want.iter().enumerate() {
                                assert_close(
                                    batch[c].0[q].to_f32s()[l],
                                    value,
                                    tol,
                                    &format!("{w}x{h} {filter:?} {wrap:?} q{q} l{l} c{c}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Single-level RGBA16F batches stay bit-exact to the scalar sampler on POT and NPOT sizes.
    #[test]
    fn sample_f16_level_4quads_matches_scalar_for_pot_and_npot_levels() {
        let us = [
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for (w, h) in [(8u32, 8u32), (5, 3), (7, 2)] {
            let mut tex = Texture::new(TextureTarget::Tex2D);
            push_f16_level(&mut tex, w, h);
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for wrap_s in wraps {
                    for wrap_t in wraps {
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        let mut batch = [Lane16::zero(); 4];
                        bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                        let level = &tex.faces[0][0];
                        let tol = if wrap_s == WrapMode::MirroredRepeat
                            || wrap_t == WrapMode::MirroredRepeat
                        {
                            1e-5
                        } else {
                            0.0
                        };
                        for q in 0..4 {
                            for l in 0..4 {
                                let want =
                                    sample_level(level, us[q][l], vs[q][l], filter, wrap_s, wrap_t);
                                for (c, &value) in want.iter().enumerate() {
                                    assert_close(
                                        batch[c].0[q].to_f32s()[l],
                                        value,
                                        tol,
                                        &format!(
                                            "f16 {w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} \
                                             q{q} l{l} c{c}"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Constant-V F16 strips take the row-hoisted kernel and match scalar bit for bit.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn sample_f16_row_hoisted_4quads_matches_scalar_bit_exact() {
        for &(w, h) in &[(8u32, 4u32), (5, 3)] {
            let mut tex = Texture::new(TextureTarget::Tex2D);
            push_f16_level(&mut tex, w, h);
            let level = &tex.faces[0][0];
            for &(v_top, v_bot) in &[(0.25f32, 0.25f32), (0.25, 0.75)] {
                let mut us = [[0.0f32; 4]; 4];
                let mut vs = [[0.0f32; 4]; 4];
                for q in 0..4 {
                    let x = 0.5 + (q * 2) as f32 / w as f32;
                    let step = 1.0 / w as f32;
                    us[q] = [x, x + step, x, x + step];
                    vs[q] = [v_top, v_top, v_bot, v_bot];
                }
                let (u, v) = (lanes16(&us), lanes16(&vs));
                for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
                    let state = SamplerState {
                        min_filter: FilterMode::Linear,
                        mag_filter: FilterMode::Linear,
                        mip_filter: MipFilterMode::None,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut out = [Lane16::zero(); 4];
                    assert!(sample_f16_level_4quads(
                        level,
                        &state,
                        FilterMode::Linear,
                        &u,
                        &v,
                        0xF,
                        &mut out,
                    ));
                    for q in 0..4 {
                        for l in 0..4 {
                            let want = sample_level(
                                level,
                                us[q][l],
                                vs[q][l],
                                FilterMode::Linear,
                                wrap,
                                wrap,
                            );
                            for (c, &value) in want.iter().enumerate() {
                                assert_eq!(
                                    out[c].0[q].to_f32s()[l].to_bits(),
                                    value.to_bits(),
                                    "{w}x{h} {wrap:?} {v_top} {v_bot} q{q} l{l} c{c}",
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// All-lanes-equal-V VRS strips take the VRS row kernel and match scalar bit for bit.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn sample_f16_vrs_row_4quads_matches_scalar_bit_exact() {
        for &(w, h) in &[(8u32, 4u32), (5, 3), (1, 1)] {
            let mut tex = Texture::new(TextureTarget::Tex2D);
            push_f16_level(&mut tex, w, h);
            let level = &tex.faces[0][0];
            for &v_all in &[0.25f32, 0.0, 1.0, -0.3] {
                let mut us = [[0.0f32; 4]; 4];
                let mut vs = [[0.0f32; 4]; 4];
                for q in 0..4 {
                    let base = 0.25 + (q * 2) as f32 / w as f32;
                    let step = 2.0 / w as f32;
                    us[q] = [base, base + step, base + 2.0 * step, base + 3.0 * step];
                    vs[q] = [v_all; 4];
                }
                let (u, v) = (lanes16(&us), lanes16(&vs));
                for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
                    let state = SamplerState {
                        min_filter: FilterMode::Linear,
                        mag_filter: FilterMode::Linear,
                        mip_filter: MipFilterMode::None,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut out = [Lane16::zero(); 4];
                    assert!(sample_f16_level_4quads(
                        level,
                        &state,
                        FilterMode::Linear,
                        &u,
                        &v,
                        0xF,
                        &mut out,
                    ));
                    for q in 0..4 {
                        for l in 0..4 {
                            let want = sample_level(
                                level,
                                us[q][l],
                                vs[q][l],
                                FilterMode::Linear,
                                wrap,
                                wrap,
                            );
                            for (c, &value) in want.iter().enumerate() {
                                assert_eq!(
                                    out[c].0[q].to_f32s()[l].to_bits(),
                                    value.to_bits(),
                                    "{w}x{h} {wrap:?} v={v_all} q{q} l{l} c{c}",
                                );
                            }
                        }
                    }
                }
            }
        }
        // Negative control: a slow texel makes the VRS row kernel decline to scalar.
        let mut slow = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut slow, 4, 4);
        if let TexelData::F16(data) = &mut slow.faces[0][0].data {
            data[0] = 0x0001;
            data[5] = 0x7c00;
        }
        let us = [[0.125f32, 0.375, 0.625, 0.875]; 4];
        let vs = [[0.5f32; 4]; 4];
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let mut out = [Lane16::zero(); 4];
        assert!(sample_f16_level_4quads(
            &slow.faces[0][0],
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0xF,
            &mut out,
        ));
        for q in 0..4 {
            for l in 0..4 {
                let want = sample_level(
                    &slow.faces[0][0],
                    us[q][l],
                    vs[q][l],
                    FilterMode::Linear,
                    WrapMode::ClampToEdge,
                    WrapMode::ClampToEdge,
                );
                for (c, &value) in want.iter().enumerate() {
                    assert_eq!(
                        out[c].0[q].to_f32s()[l].to_bits(),
                        value.to_bits(),
                        "slow q{q} l{l} c{c}",
                    );
                }
            }
        }
    }

    /// Clamp fast paths match scalar wrap and `sample_level` on edge and non-finite UVs.
    #[test]
    fn clamp_batches_match_scalar_on_edge_and_nonfinite_uv() {
        let coords = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.0,
            0.0,
            -1e-7,
            1.0,
            1.0 - 1e-7,
            -1.0,
            1.0 + 1e-7,
            3.0e9,
            -3.0e9,
            1.0e30,
            -1.0e30,
            f32::MAX,
            f32::MIN,
            0.5,
            -0.25,
            0.999_999_9,
            1.000_000_1,
            9_223_372_036_854_775_808.0,
            -9_223_372_036_854_775_808.0,
            0.125,
            0.875,
        ];
        for size in [1u32, 2, 3, 5, 8, 16] {
            let max = size as i32 - 1;
            for chunk in coords.chunks(4) {
                let c = Lane4::from_f32s(chunk[0], chunk[1], chunk[2], chunk[3]);
                let got_n = tap_array(clamp_nearest_taps(c, max));
                let (x0, x1, fr) = clamp_linear_taps(c, max);
                let (got_x0, got_x1, got_fr) = (tap_array(x0), tap_array(x1), fr.to_f32s());
                for l in 0..4 {
                    let t = chunk[l];
                    let want_n = wrap_index(
                        (t * size as f32).floor() as i64,
                        size,
                        WrapMode::ClampToEdge,
                    );
                    assert_eq!(got_n[l], want_n, "nearest size {size} t {t}");
                    let (want_x0, want_x1, want_fr) = wrap_coord(t, size, WrapMode::ClampToEdge);
                    assert_eq!(
                        (got_x0[l], got_x1[l]),
                        (want_x0, want_x1),
                        "linear taps size {size} t {t}",
                    );
                    assert_eq!(
                        got_fr[l].to_bits(),
                        want_fr.to_bits(),
                        "linear frac size {size} t {t}",
                    );
                }
            }
            let mut state = 0x1234_5678u32;
            for _ in 0..64 {
                let mut vals = [0.0f32; 4];
                for slot in &mut vals {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *slot = f32::from_bits(state);
                }
                let c = Lane4::from_f32s(vals[0], vals[1], vals[2], vals[3]);
                let got_n = tap_array(clamp_nearest_taps(c, max));
                let (x0, x1, fr) = clamp_linear_taps(c, max);
                let (got_x0, got_x1, got_fr) = (tap_array(x0), tap_array(x1), fr.to_f32s());
                for l in 0..4 {
                    let t = vals[l];
                    let want_n = wrap_index(
                        (t * size as f32).floor() as i64,
                        size,
                        WrapMode::ClampToEdge,
                    );
                    assert_eq!(got_n[l], want_n, "random nearest size {size} t {t}");
                    let (want_x0, want_x1, want_fr) = wrap_coord(t, size, WrapMode::ClampToEdge);
                    assert_eq!(
                        (got_x0[l], got_x1[l]),
                        (want_x0, want_x1),
                        "random linear taps size {size} t {t}",
                    );
                    assert_eq!(
                        got_fr[l].to_bits(),
                        want_fr.to_bits(),
                        "random linear frac size {size} t {t}",
                    );
                }
            }
        }
        let mut us = [[0.0f32; 4]; 4];
        let mut vs = [[0.0f32; 4]; 4];
        for i in 0..16 {
            us[i / 4][i % 4] = coords[i % coords.len()];
            vs[i / 4][i % 4] = coords[(i * 7 + 3) % coords.len()];
        }
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let active = Lane16::all_ones();
        for (w, h) in [(1u32, 1u32), (2, 2), (3, 5), (8, 4), (7, 3)] {
            let mut depth = Texture::new(TextureTarget::Tex2D);
            let depths: Vec<f32> = (0..(w * h) as usize)
                .map(|i| (i as f32 + 0.25) / (w * h) as f32)
                .collect();
            depth.upload_depth_f32(0, 0, w, h, &depths).expect("depth");
            let mut f16 = Texture::new(TextureTarget::Tex2D);
            push_f16_level(&mut f16, w, h);
            for filter in [FilterMode::Nearest, FilterMode::Linear] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: MipFilterMode::None,
                    wrap_s: WrapMode::ClampToEdge,
                    wrap_t: WrapMode::ClampToEdge,
                    ..SamplerState::default()
                };
                for (name, tex) in [("depth", &depth), ("f16", &f16)] {
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, tex, state));
                    let mut batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                    let level = &tex.faces[0][0];
                    for q in 0..4 {
                        for l in 0..4 {
                            let want = sample_level(
                                level,
                                us[q][l],
                                vs[q][l],
                                filter,
                                WrapMode::ClampToEdge,
                                WrapMode::ClampToEdge,
                            );
                            for (c, &value) in want.iter().enumerate() {
                                let got = batch[c].0[q].to_f32s()[l];
                                assert_eq!(
                                    got.to_bits(),
                                    value.to_bits(),
                                    "{name} {w}x{h} {filter:?} q{q} l{l} c{c} uv=({},{})",
                                    us[q][l],
                                    vs[q][l],
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Clamp shadow batches match the per-lane reference on non-finite and huge UVs.
    #[test]
    fn clamp_shadow_batches_match_scalar_on_edge_and_nonfinite_uv() {
        let coords = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.0,
            0.0,
            -1e-7,
            1.0,
            1.0 - 1e-7,
            3.0e9,
            -3.0e9,
            1.0e30,
            -1.0e30,
            f32::MAX,
            f32::MIN,
            0.5,
            -0.25,
        ];
        let mut us = [[0.0f32; 4]; 4];
        let mut vs = [[0.0f32; 4]; 4];
        for i in 0..16 {
            us[i / 4][i % 4] = coords[i % coords.len()];
            vs[i / 4][i % 4] = coords[(i * 5 + 1) % coords.len()];
        }
        let refs = [[0.0f32, 0.25, 0.5, 0.75]; 4];
        let (u, v, rz) = (lanes16(&us), lanes16(&vs), lanes16(&refs));
        let active = Lane16::all_ones();
        for (w, h) in [(1u32, 1u32), (4, 4), (5, 3)] {
            let tex = gradient_depth(w, h);
            for filter in [FilterMode::Nearest, FilterMode::Linear] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: MipFilterMode::None,
                    wrap_s: WrapMode::ClampToEdge,
                    wrap_t: WrapMode::ClampToEdge,
                    compare_mode: 0x884E,
                    compare_func: 0x0203,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let out = bound.sample_2d_shadow_16(0, &u, &v, &rz, &active);
                let got = out.to_array();
                for q in 0..4 {
                    for l in 0..4 {
                        let want = sample_shadow_lane(
                            &tex,
                            &state,
                            us[q][l].to_bits(),
                            vs[q][l].to_bits(),
                            refs[q][l].to_bits(),
                        );
                        let idx = q * 4 + l;
                        assert_eq!(
                            got[idx].to_bits(),
                            want.to_bits(),
                            "{filter:?} {w}x{h} q{q} l{l} uv=({},{})",
                            us[q][l],
                            vs[q][l],
                        );
                    }
                }
            }
        }
    }

    /// Non-RGBA16F levels and mipmapped F16 chains keep the scalar path and match it.
    #[test]
    fn sample_f16_level_4quads_rejects_other_formats_and_mipmapped_chains() {
        let us = [
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            ..SamplerState::default()
        };
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut tex, 8, 8);
        let mut out = [Lane16::zero(); 4];
        let mut wrong = tex.faces[0][0].clone();
        wrong.format = TexFormat::Rgba8;
        assert!(!sample_f16_level_4quads(
            &wrong,
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0xF,
            &mut out
        ));
        let mut srgb = tex.faces[0][0].clone();
        srgb.format = TexFormat::Srgb8Alpha8;
        assert!(!sample_f16_level_4quads(
            &srgb,
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0xF,
            &mut out
        ));

        let mut mip = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut mip, 8, 8);
        push_f16_level(&mut mip, 4, 4);
        for mip_filter in [MipFilterMode::Nearest, MipFilterMode::Linear] {
            let mip_state = SamplerState {
                mip_filter,
                ..state
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &mip, mip_state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
            for q in 0..4 {
                let want = mip.sample_2d(&mip_state, u.0[q], v.0[q]);
                for c in 0..4 {
                    assert_eq!(
                        batch[c].0[q].to_bits(),
                        want[c].to_bits(),
                        "{mip_filter:?} q{q} c{c}"
                    );
                }
            }
        }
    }

    /// Zero-fraction RGBA16F quads match the scalar sampler for every half bit pattern,
    /// including signed zero, subnormals, infinities and NaN in every corner.
    #[test]
    fn sample_f16_zero_fraction_matches_scalar_for_every_half_pattern() {
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let u = Lane16::splat_f32(0.25);
        let v = Lane16::splat_f32(0.25);
        let mut level = MipLevel {
            width: 2,
            height: 2,
            depth: 1,
            format: TexFormat::Rgba16F,
            data: TexelData::F16(vec![0; 16]),
        };
        let mut out = [Lane16::zero(); 4];
        let check = |level: &MipLevel, out: &mut [Lane16; 4]| {
            assert!(sample_f16_level_4quads(
                level,
                &state,
                FilterMode::Linear,
                &u,
                &v,
                0x1,
                out,
            ));
            let want = sample_level(
                level,
                0.25,
                0.25,
                FilterMode::Linear,
                WrapMode::ClampToEdge,
                WrapMode::ClampToEdge,
            );
            for c in 0..4 {
                for l in 0..4 {
                    assert_eq!(
                        out[c].0[0].to_f32s()[l].to_bits(),
                        want[c].to_bits(),
                        "channel {c} lane {l}"
                    );
                }
            }
        };
        for p in 0..=0xffffu16 {
            {
                let TexelData::F16(data) = &mut level.data else {
                    unreachable!()
                };
                data.fill(0x3c00);
                data[..4].fill(p);
            }
            check(&level, &mut out);
            {
                let TexelData::F16(data) = &mut level.data else {
                    unreachable!()
                };
                data.fill(0x3c00);
                for texel in 1..4 {
                    data[texel * 4..texel * 4 + 4].fill(p);
                }
            }
            check(&level, &mut out);
        }
        let edges = [
            0x0000u16, 0x8000, 0x3c00, 0xbc00, 0x7c00, 0xfc00, 0x7e00, 0x0001,
        ];
        for &a in &edges {
            for &b in &edges {
                for &c in &edges {
                    for &d in &edges {
                        let px = [a, b, c, d];
                        {
                            let TexelData::F16(data) = &mut level.data else {
                                unreachable!()
                            };
                            data.fill(0x3c00);
                            data[..4].copy_from_slice(&px);
                        }
                        check(&level, &mut out);
                        {
                            let TexelData::F16(data) = &mut level.data else {
                                unreachable!()
                            };
                            data.fill(0x3c00);
                            for texel in 1..4 {
                                data[texel * 4..texel * 4 + 4].copy_from_slice(&px);
                            }
                        }
                        check(&level, &mut out);
                    }
                }
            }
        }
    }

    /// POT `textureGrad` batches keep the SIMD kernel when the four quads land on different
    /// level pairs, instead of dropping the whole batch to the per-lane sampler.
    #[test]
    fn sample_2d_lod_16_groups_divergent_pot_quad_levels() {
        let tex = upload_u8_chain(&[16, 8, 4, 2]);
        let active = Lane16::all_ones();
        let us = [
            [0.13f32, 0.37, 0.61, 0.89],
            [0.07, 0.29, 0.53, 0.81],
            [0.17, 0.41, 0.73, 0.97],
            [0.23, 0.47, 0.71, 0.83],
        ];
        let vs = [
            [0.21f32, 0.43, 0.67, 0.93],
            [0.11, 0.31, 0.59, 0.87],
            [0.19, 0.39, 0.69, 0.91],
            [0.27, 0.49, 0.77, 0.95],
        ];
        let (u, v) = (lanes16(&us), lanes16(&vs));
        // Linear: one level pair per quad, (0,1), (1,2), (2,3) and the last level only.
        let linear = Lane16([
            Lane4::from_f32s(0.2, 0.8, 0.2, 0.8),
            Lane4::from_f32s(1.2, 1.8, 1.2, 1.8),
            Lane4::from_f32s(2.2, 2.8, 2.2, 2.8),
            Lane4::splat_f32(3.0),
        ]);
        // Nearest: one level per quad, 0, 1, 2 and 3.
        let nearest = Lane16([
            Lane4::splat_f32(0.2),
            Lane4::splat_f32(1.2),
            Lane4::splat_f32(2.2),
            Lane4::splat_f32(3.2),
        ]);
        let cases = [
            (linear, MipFilterMode::Linear),
            (nearest, MipFilterMode::Nearest),
        ];
        for (lod, mip_filter) in cases {
            let state = SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let lods = lod.0.map(|l| l.to_f32s());
            let keys: [(usize, usize); 4] = core::array::from_fn(|q| {
                let lod = state.clamp_lod(lods[q][0]);
                let (lo, hi, _) = mip_levels(lod, state.mip_filter, 3);
                (lo, hi)
            });
            // Negative control: the batch really is divergent across all four quads.
            assert_ne!(keys[0], keys[1], "{keys:?}");
            assert_ne!(keys[1], keys[2], "{keys:?}");
            assert_ne!(keys[2], keys[3], "{keys:?}");
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                &format!("{state:?} {keys:?}"),
            );
        }
    }

    /// The NPOT gather must return the same words as plain `y * w + x` indexing across wraps.
    #[test]
    fn npot_row_taps_match_row_major_indexing_across_wraps() {
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        for &(w, h) in &[(1u32, 1u32), (3, 5), (5, 3), (7, 2), (360, 1)] {
            let (level, _) = paired_levels(w, h);
            let TexelData::U8(bytes) = &level.data else {
                unreachable!("u8 level")
            };
            let pixels = bytes.as_chunks::<4>().0;
            let us = [0.5f32, 0.0, 1.0, 0.999];
            let vs = [0.5f32, 0.999, 0.0, 1.25];
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let (Some(x), Some(y)) = (
                        fast_taps_axis(axis_wrap(w, wrap_s), u),
                        fast_taps_axis(axis_wrap(h, wrap_t), v),
                    ) else {
                        continue;
                    };
                    let taps = row_taps(pixels, w as usize, x, y);
                    let row_major = masked_taps_row_major(pixels, w as usize, x, y);
                    assert_eq!(taps, row_major, "{w}x{h} {wrap_s:?} {wrap_t:?}");
                }
            }
        }
    }

    /// Builds a compact level and the expanded level it must sample identically to.
    fn packed_and_reference(
        format: TexFormat,
        width: u32,
        height: u32,
        decoded: TexelData,
    ) -> (MipLevel, MipLevel) {
        let reference_format = if decoded.stores_float() {
            TexFormat::Rgba32F
        } else {
            TexFormat::Rgba8
        };
        let reference = MipLevel {
            width,
            height,
            depth: 1,
            format: reference_format,
            data: decoded.clone(),
        };
        let packed = pack_decoded(decoded, format, width, height, 1);
        assert!(
            !matches!(packed, TexelData::U8(_)),
            "{format:?} did not pack"
        );
        (
            MipLevel {
                width,
                height,
                depth: 1,
                format,
                data: packed,
            },
            reference,
        )
    }

    /// Every compact variant must sample and fetch bit-identically to its expanded form.
    #[test]
    fn compact_payloads_sample_bit_exactly_like_expanded_storage() {
        let cases = [
            (TexFormat::R8, 0x1903u32, 1usize, false),
            (TexFormat::Alpha8, 0x1906, 1, false),
            (TexFormat::Luminance8, 0x1909, 1, false),
            (TexFormat::Rg8, 0x8227, 2, false),
            (TexFormat::LuminanceAlpha8, 0x190A, 2, false),
            (TexFormat::Rgb8, 0x1907, 3, false),
            (TexFormat::Depth32F, 0x1902, 1, true),
        ];
        let (w, h) = (512u32, 512u32);
        for (format, src_gl, channels, float) in cases {
            let mut bytes = Vec::new();
            let mut floats = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    let v = ((x * 17 + y * 5) % 256) as u8;
                    let texel = match format {
                        TexFormat::Alpha8 => [0, 0, 0, v],
                        TexFormat::Luminance8 => [v, v, v, 255],
                        TexFormat::LuminanceAlpha8 => [v, v, v, ((x * 31 + y) % 256) as u8],
                        TexFormat::Rg8 => [v, ((x * 7 + y * 13) % 256) as u8, 0, 255],
                        TexFormat::Rgb8 => [
                            v,
                            ((x * 3 + y * 11) % 256) as u8,
                            ((x + y) % 256) as u8,
                            255,
                        ],
                        TexFormat::Depth32F => [v, v, v, 255],
                        _ => [v, 0, 0, 255],
                    };
                    bytes.extend_from_slice(&texel);
                    floats.extend(texel.iter().map(|b| from_u8(*b)));
                }
            }
            assert_eq!(channels, SrcFormat::from_gl(src_gl).unwrap().channels());
            let decoded = if float {
                TexelData::F32(floats)
            } else {
                TexelData::U8(bytes)
            };
            let (packed, reference) = packed_and_reference(format, w, h, decoded);
            for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
                for &wrap in &[
                    WrapMode::Repeat,
                    WrapMode::ClampToEdge,
                    WrapMode::MirroredRepeat,
                ] {
                    for &(s, t) in &[
                        (0.0f32, 0.0f32),
                        (0.5, 0.5),
                        (0.9375, 0.3125),
                        (1.25, -0.25),
                    ] {
                        assert_eq!(
                            sample_level(&packed, s, t, filter, wrap, wrap),
                            sample_level(&reference, s, t, filter, wrap, wrap),
                            "{format:?} {filter:?} {wrap:?} at ({s}, {t})"
                        );
                    }
                }
            }
            for y in 0..h {
                for x in 0..w {
                    assert_eq!(
                        fetch_texel(&packed, x as usize, y as usize),
                        fetch_texel(&reference, x as usize, y as usize),
                        "{format:?} fetch ({x}, {y})"
                    );
                }
            }
            // Negative control: the packed payload really is smaller than the expanded one.
            assert!(
                packed.data.byte_size() < reference.data.byte_size(),
                "{format:?}"
            );
        }
    }

    /// Every packed texel load must equal `read_texel_fmt`, the compact storage contract.
    #[test]
    fn packed_texel_loads_match_the_compact_read_path() {
        // Rgb565 is 16 bits wide, so every word is checked.
        let words: Vec<u16> = (0..=u16::MAX).collect();
        let src = Rgb565Slice(&words);
        let data = TexelData::Rgb565(words.clone());
        for (i, &v) in words.iter().enumerate() {
            let want = read_texel_fmt(&data, TexFormat::Rgba8, i);
            let got = src.load_rgba8(i).to_le_bytes().map(from_u8);
            assert_eq!(got, want, "Rgb565 word {v:#06x}");
        }
        // Rgb8 keeps one pad byte, so the last texel's fourth read is that pad.
        let bytes: Vec<u8> = (0..=255u8)
            .flat_map(|v| [v, v.wrapping_mul(3), v.wrapping_mul(7)])
            .chain([0])
            .collect();
        let src = Rgb8Slice(&bytes);
        let data = TexelData::Rgb8(bytes.clone());
        for i in 0..256 {
            let want = read_texel_fmt(&data, TexFormat::Rgba8, i);
            let got = src.load_rgba8(i).to_le_bytes().map(from_u8);
            assert_eq!(got, want, "Rgb8 texel {i}");
            assert_eq!(src.load_rgba8(i) >> 24, 0xff, "Rgb8 alpha {i}");
        }
    }

    /// Expands every level of `tex` to `U8` storage, the payload the packed kernels must match.
    fn expanded_u8(tex: &Texture) -> Texture {
        let mut out = tex.clone();
        for level in out.faces.iter_mut().flatten() {
            let count = (level.width as usize)
                .saturating_mul(level.height as usize)
                .saturating_mul(level.depth.max(1) as usize);
            let mut bytes = Vec::with_capacity(count * 4);
            for i in 0..count {
                for c in read_level_texel(level, i) {
                    bytes.push(to_u8(c));
                }
            }
            level.data = TexelData::U8(bytes);
        }
        out
    }

    /// Packs a `width x height` opaque texture into `Rgb8`/`Rgb565` plus its `U8` reference.
    fn packed_parity_pair(
        width: u32,
        height: u32,
        mipmaps: bool,
        rgb565: bool,
    ) -> (Texture, Texture) {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let px = [(x * 7 + y * 3) as u8, (y * 5 + 9) as u8, (x + y) as u8, 255];
                bytes.extend_from_slice(&px);
            }
        }
        let mut packed = upload_rgba8(width, height, &bytes);
        if mipmaps {
            packed.generate_mipmaps();
        }
        if rgb565 {
            packed.pack_rgb565_diffuse();
            assert!(
                matches!(packed.faces[0][0].data, TexelData::Rgb565(_)),
                "{width}x{height}"
            );
        } else {
            assert!(
                matches!(packed.faces[0][0].data, TexelData::Rgb8(_)),
                "{width}x{height}"
            );
        }
        let reference = expanded_u8(&packed);
        assert!(matches!(reference.faces[0][0].data, TexelData::U8(_)));
        (packed, reference)
    }

    /// The packed 4-quad kernels must equal both the RGBA8 batch kernels on the same pixels
    /// and per-quad `sample_level0_quad`/`sample_levels_quad`, bit for bit.
    #[test]
    fn packed_rgb8_and_rgb565_4quad_paths_match_u8_and_per_quad_sampling() {
        let u = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 5.0) * 0.211));
        let v = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 2.0) * 0.137));
        // A uniform LOD per quad and a different one per quad, to cover both batch arms.
        let lod = Lane16::from_array(core::array::from_fn(|i| [(-0.5f32), 0.2, 1.5, 6.2][i / 4]));
        let active =
            Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(13.0));
        let states = [
            (
                "LINEAR",
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::None,
            ),
            (
                "NEAREST",
                FilterMode::Nearest,
                FilterMode::Nearest,
                MipFilterMode::None,
            ),
            (
                "LINEAR_MIPMAP_NEAREST",
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::Nearest,
            ),
            (
                "NEAREST_MIPMAP_NEAREST",
                FilterMode::Nearest,
                FilterMode::Nearest,
                MipFilterMode::Nearest,
            ),
            (
                "LINEAR_MIPMAP_LINEAR",
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::Linear,
            ),
        ];
        let cases = [
            (512u32, 512u32, true, [(WrapMode::Repeat, WrapMode::Repeat)]),
            (
                512,
                512,
                true,
                [(WrapMode::ClampToEdge, WrapMode::ClampToEdge)],
            ),
            (
                600,
                500,
                false,
                [(WrapMode::ClampToEdge, WrapMode::ClampToEdge)],
            ),
        ];
        for &(w, h, mipmaps, wraps) in &cases {
            for &rgb565 in &[false, true] {
                let (packed, reference) = packed_parity_pair(w, h, mipmaps, rgb565);
                for &(wrap_s, wrap_t) in &wraps {
                    for (label, min_f, mag_f, mip) in states {
                        let state = SamplerState {
                            min_filter: min_f,
                            mag_filter: mag_f,
                            mip_filter: mip,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        // Routing guard: the packed level must resolve to the packed kernels,
                        // and the reference level to the RGBA8 ones.
                        let base = &packed.faces[0][0];
                        let got_kind = any_fast_level(base, &state);
                        assert!(matches!(got_kind, Some(FastLevel::Packed(_))), "{label}");
                        let ref_kind = any_fast_level(&reference.faces[0][0], &state);
                        assert!(matches!(
                            ref_kind,
                            Some(FastLevel::Pot(_) | FastLevel::Npot(_))
                        ));
                        let mut got = BoundSamplers::new();
                        let mut want = BoundSamplers::new();
                        assert!(got.bind(0, &packed, state));
                        assert!(want.bind(0, &reference, state));
                        let mut batch = [Lane16::zero(); 4];
                        let mut expected = [Lane16::zero(); 4];
                        got.sample_2d_16(0, &u, &v, &active, &mut batch);
                        want.sample_2d_16(0, &u, &v, &active, &mut expected);
                        let mut batch_lod = [Lane16::zero(); 4];
                        let mut expected_lod = [Lane16::zero(); 4];
                        got.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
                        want.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut expected_lod);
                        let mut nonzero = false;
                        for q in 0..4 {
                            let (per_quad, per_quad_lod) = if active.0[q].any_true() {
                                (
                                    got.sample_2d(0, u.0[q], v.0[q]),
                                    got.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                                )
                            } else {
                                ([Lane4::zero(); 4], [Lane4::zero(); 4])
                            };
                            for c in 0..4 {
                                let case =
                                    format!("{w}x{h} 565={rgb565} {label} {wrap_s:?} q{q} c{c}");
                                assert_eq!(
                                    batch[c].0[q].to_bits(),
                                    expected[c].0[q].to_bits(),
                                    "{case}"
                                );
                                assert_eq!(
                                    batch_lod[c].0[q].to_bits(),
                                    expected_lod[c].0[q].to_bits(),
                                    "{case}"
                                );
                                assert_eq!(
                                    batch[c].0[q].to_bits(),
                                    per_quad[c].to_bits(),
                                    "{case}"
                                );
                                assert_eq!(
                                    batch_lod[c].0[q].to_bits(),
                                    per_quad_lod[c].to_bits(),
                                    "{case}"
                                );
                                nonzero |= batch[c].0[q].to_f32s()[0] > 0.0;
                            }
                        }
                        assert!(nonzero, "{w}x{h} {label} sampled nothing");
                    }
                }
            }
        }
    }

    /// Byte sizes must reflect the packed storage, and small levels must stay expanded.
    #[test]
    fn packed_byte_sizes_cut_storage_without_touching_small_levels() {
        let mut depth = Texture::new(TextureTarget::Tex2D);
        let depths = vec![0.5f32; 1024 * 1024];
        depth
            .upload_depth_f32(0, 0, 1024, 1024, &depths)
            .expect("depth upload");
        assert_eq!(depth.level_bytes(0, 0), 4 * 1024 * 1024, "1024^2 depth");
        assert!(matches!(depth.faces[0][0].data, TexelData::Depth(_)));

        let mut r8 = Texture::new(TextureTarget::Tex2D);
        r8.upload_2d_src(
            0,
            0,
            512,
            512,
            TexFormat::R8,
            0x1903,
            TexDataType::UnsignedByte,
            Some(&vec![9u8; 512 * 512]),
            UnpackParams::default(),
        )
        .expect("r8 upload");
        assert_eq!(r8.level_bytes(0, 0), 256 * 1024, "512^2 R8");

        let mut rg8 = Texture::new(TextureTarget::Tex2D);
        rg8.upload_2d_src(
            0,
            0,
            512,
            512,
            TexFormat::Rg8,
            0x8227,
            TexDataType::UnsignedByte,
            Some(&vec![9u8; 512 * 512 * 2]),
            UnpackParams::default(),
        )
        .expect("rg8 upload");
        assert_eq!(rg8.level_bytes(0, 0), 512 * 1024, "512^2 Rg8");

        let mut opaque = Texture::new(TextureTarget::Tex2D);
        opaque
            .upload_2d_src(
                0,
                0,
                512,
                512,
                TexFormat::Rgba8,
                0x1908,
                TexDataType::UnsignedByte,
                Some(&[1u8, 2, 3, 255].repeat(512 * 512)),
                UnpackParams::default(),
            )
            .expect("opaque upload");
        assert_eq!(
            opaque.level_bytes(0, 0),
            512 * 512 * 3 + 1,
            "512^2 opaque RGBA8"
        );

        let mut translucent = Texture::new(TextureTarget::Tex2D);
        translucent
            .upload_2d_src(
                0,
                0,
                512,
                512,
                TexFormat::Rgba8,
                0x1908,
                TexDataType::UnsignedByte,
                Some(&[1u8, 2, 3, 128].repeat(512 * 512)),
                UnpackParams::default(),
            )
            .expect("translucent upload");
        assert_eq!(
            translucent.level_bytes(0, 0),
            512 * 512 * 4,
            "translucent stays U8"
        );

        let small = gradient(256, 256);
        assert_eq!(small.level_bytes(0, 0), 256 * 256 * 4, "256^2 stays U8");
        assert!(matches!(small.faces[0][0].data, TexelData::U8(_)));
    }

    /// A large opaque RGB upload keeps packed storage through mip generation and samples
    /// bit-exactly like the expanded RGBA8 payload it replaces.
    #[test]
    fn large_rgb8_level_packs_through_mips_and_samples_like_u8() {
        let w = 1024u32;
        let bytes: Vec<u8> = (0..w * w)
            .flat_map(|i| {
                [
                    (i % 251) as u8,
                    ((i * 7) % 253) as u8,
                    ((i * 13) % 249) as u8,
                    255,
                ]
            })
            .collect();
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d_src(
            0,
            0,
            w,
            w,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("upload");
        assert!(matches!(tex.faces[0][0].data, TexelData::Rgb8(_)));
        tex.generate_mipmaps();
        assert!(
            matches!(tex.faces[0][1].data, TexelData::Rgb8(_)),
            "512^2 mip stays Rgb8"
        );
        assert!(
            matches!(tex.faces[0][2].data, TexelData::U8(_)),
            "256^2 mip stays U8"
        );

        // The expanded payload is the reference the packed storage must sample identically.
        let reference = expanded_u8(&tex);
        assert!(matches!(reference.faces[0][0].data, TexelData::U8(_)));
        let state = SamplerState {
            mip_filter: MipFilterMode::Linear,
            ..SamplerState::default()
        };
        for &(s, t) in &[(0.25f32, 0.25f32), (0.75, 0.5), (0.999, 0.001)] {
            let (u, v) = (Lane4::splat_f32(s), Lane4::splat_f32(t));
            let got = tex.sample_2d(&state, u, v);
            let want = reference.sample_2d(&state, u, v);
            for c in 0..4 {
                assert_eq!(
                    got[c].to_f32s()[0].to_bits(),
                    want[c].to_f32s()[0].to_bits(),
                    "c{c} at ({s}, {t})"
                );
            }
        }
        let fetch = tex.texel_fetch_2d(Lane4::splat_f32(3.0), Lane4::splat_f32(5.0), Lane4::zero());
        let want = fetch_texel(&reference.faces[0][0], 3, 5);
        for c in 0..4 {
            assert_eq!(
                fetch[c].to_f32s()[0].to_bits(),
                want[c].to_bits(),
                "fetch c{c}"
            );
        }
    }

    /// A partial write with alpha below 255 and an FBO writeback both expand packed storage.
    #[test]
    fn packed_levels_promote_to_u8_on_partial_write_and_fbo_writeback() {
        let w = 512u32;
        let opaque: Vec<u8> = [1u8, 2, 3, 255].repeat(w as usize * w as usize);
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d_src(
            0,
            0,
            w,
            w,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&opaque),
            UnpackParams::default(),
        )
        .expect("upload");
        assert!(matches!(tex.faces[0][0].data, TexelData::Rgb8(_)));

        // texSubImage2D with translucent pixels must promote the whole level, not corrupt it.
        tex.sub_image_2d_src(
            0,
            0,
            4,
            4,
            2,
            2,
            0x1908,
            TexDataType::UnsignedByte,
            &[10u8, 20, 30, 40].repeat(4),
            UnpackParams::default(),
        )
        .expect("sub image");
        assert!(matches!(tex.faces[0][0].data, TexelData::U8(_)));
        assert_eq!(tex.level_bytes(0, 0), w as usize * w as usize * 4);
        let px = sample_2d_at(
            &tex,
            &nearest_state(WrapMode::ClampToEdge),
            4.5 / w as f32,
            4.5 / w as f32,
        );
        assert_eq!(px, [from_u8(10), from_u8(20), from_u8(30), from_u8(40)]);

        // The FBO writeback path replaces the level with expanded RGBA8 rows.
        let mut plane = vec![0u8; w as usize * w as usize * 4];
        for (i, px) in plane.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[(i % 256) as u8, 7, 9, 255]);
        }
        tex.upload_2d_flipped(0, 0, w, w, &plane);
        assert!(matches!(tex.faces[0][0].data, TexelData::U8(_)));
        let got = sample_2d_at(&tex, &nearest_state(WrapMode::ClampToEdge), 0.0, 0.0);
        // `upload_2d_flipped` stores plane row `r` as level row `h - 1 - r`.
        assert_eq!(
            got,
            [
                from_u8((w as usize * (w as usize - 1)) as u8),
                from_u8(7),
                from_u8(9),
                1.0
            ]
        );
    }

    /// A large opaque diffuse gradient packs to 2 B/texel; a lavender tangent-space normal map
    /// is detected and keeps its lossless `Rgb8` storage.
    #[test]
    fn rgb565_diffuse_packs_large_opaque_but_keeps_normal_maps() {
        let w = 512usize;
        let mut diffuse = Vec::with_capacity(w * w * 4);
        for y in 0..w {
            for x in 0..w {
                let blue = ((x * 7 + y * 3) % 256) as u8;
                diffuse.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, blue, 255]);
            }
        }
        assert!(
            !is_likely_normal_map(&diffuse),
            "a diffuse gradient is not a normal map"
        );
        let mut tex = upload_rgba8(w as u32, w as u32, &diffuse);
        assert!(matches!(tex.faces[0][0].data, TexelData::Rgb8(_)));
        let before = tex.byte_size();
        tex.pack_rgb565_diffuse();
        assert!(matches!(tex.faces[0][0].data, TexelData::Rgb565(_)));
        assert_eq!(tex.byte_size(), w * w * 2, "565 stores two bytes per texel");
        assert!(tex.byte_size() < before);
        // The decode expands by bit replication and forces alpha to one.
        let px = read_level_texel(&tex.faces[0][0], 0);
        let want = pack565(diffuse[0], diffuse[1], diffuse[2]);
        assert_eq!(
            px,
            [
                from_u8(expand565_r(want)),
                from_u8(expand565_g(want)),
                from_u8(expand565_b(want)),
                1.0
            ]
        );

        let mut normal = Vec::with_capacity(w * w * 4);
        for _ in 0..w * w {
            normal.extend_from_slice(&[128, 128, 240, 255]);
        }
        assert!(
            is_likely_normal_map(&normal),
            "lavender blue-dominant pixels are a normal map"
        );
        let mut ntex = upload_rgba8(w as u32, w as u32, &normal);
        assert!(matches!(ntex.faces[0][0].data, TexelData::Rgb8(_)));
        let nbytes = ntex.byte_size();
        ntex.pack_rgb565_diffuse();
        assert!(
            matches!(ntex.faces[0][0].data, TexelData::Rgb8(_)),
            "normal maps stay lossless"
        );
        assert_eq!(ntex.byte_size(), nbytes);
    }

    /// `texStorage` fixes the level count, so `generate_mipmaps` must not allocate past it.
    #[test]
    fn generate_mipmaps_stops_at_the_immutable_level_count() {
        let mut one = Texture::new(TextureTarget::Tex2D);
        one.allocate_storage_fmt(1, 256, 256, TexFormat::Rgba8)
            .expect("storage");
        let base = one.byte_size();
        assert_eq!(base, 256 * 256 * 4);
        one.generate_mipmaps();
        assert_eq!(
            one.mip_count(),
            1,
            "one immutable level means no sub-levels"
        );
        assert_eq!(one.byte_size(), base);

        // Negative control: four immutable levels keep the chain at four.
        let mut four = Texture::new(TextureTarget::Tex2D);
        four.allocate_storage_fmt(4, 256, 256, TexFormat::Rgba8)
            .expect("storage");
        four.generate_mipmaps();
        assert_eq!(four.mip_count(), 4);
        assert_eq!(
            four.byte_size(),
            (256 * 256 + 128 * 128 + 64 * 64 + 32 * 32) * 4
        );

        // A mutable texture still grows a full chain to 1x1.
        let mut mutable = gradient(256, 256);
        mutable.generate_mipmaps();
        assert_eq!(mutable.mip_count(), 9);
    }

    /// `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT` move a 3D source and never a 2D one.
    #[test]
    fn decode_ignores_image_state_for_a_2d_transfer() {
        let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| (i % 251) as u8).collect();
        let unpack = UnpackParams {
            image_height: 8,
            skip_images: 1,
            ..UnpackParams::default()
        };
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d_src(
            0,
            0,
            4,
            4,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&pixels),
            unpack,
        )
        .expect("a 2D upload ignores image state");
        assert_eq!(tex.faces[0][0].data.byte_size(), pixels.len());
        let stored = tex.copy_rgba8(0, 0).expect("level 0").2;
        assert_eq!(stored, pixels);

        // Negative control: the same state on a 3D transfer needs a second image.
        let mut volume = Texture::new(TextureTarget::Tex3D);
        let err = volume.upload_3d(
            0,
            4,
            4,
            1,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&pixels),
            unpack,
        );
        assert_eq!(err, Err(GL_INVALID_VALUE));
    }

    /// Uploads a width x height sRGB texture with varying bytes, including non-opaque alpha.
    fn srgb_gradient(width: u32, height: u32, format: TexFormat) -> Texture {
        let mut bytes = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let r = (x * 53 + y * 29 + 7) as u8;
                let g = (x * 17 + y * 61 + 3) as u8;
                let b = (x * 91 + y * 13 + 11) as u8;
                let a = (x * 37 + y * 43 + 19) as u8;
                if format == TexFormat::Srgb8 {
                    bytes.extend_from_slice(&[r, g, b]);
                } else {
                    bytes.extend_from_slice(&[r, g, b, a]);
                }
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            width,
            height,
            format,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("srgb upload");
        tex
    }

    /// The sRGB LUT matches the IEC 61966-2-1 transfer within 1 ULP, and the direct U8
    /// decode matches the scalar `read_texel_fmt` + `srgb_rgba` decode bit for bit.
    #[test]
    fn srgb_lut_matches_piecewise_formula_and_scalar_decode() {
        for b in 0..=255u32 {
            let c = f64::from(b) / 255.0;
            let want = if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            } as f32;
            let got = SRGB_TO_LINEAR[b as usize];
            let delta = i64::from(got.to_bits()) - i64::from(want.to_bits());
            assert!(delta.abs() <= 1, "byte {b}: {got} vs {want} ({delta} ULP)");
            let byte = b as u8;
            let scalar = srgb_channel(from_u8(byte));
            assert_eq!(scalar.to_bits(), got.to_bits(), "byte {b} scalar decode");
            let px = [byte, byte.wrapping_mul(37), 255 - byte, byte];
            let decoded = srgb_u8_to_lane4(px).to_f32s();
            let data = TexelData::U8(px.to_vec());
            let reference = srgb_rgba(read_texel_fmt(&data, TexFormat::Srgb8Alpha8, 0));
            for ch in 0..4 {
                assert_eq!(
                    decoded[ch].to_bits(),
                    reference[ch].to_bits(),
                    "byte {b} channel {ch}"
                );
            }
        }
        assert_eq!(SRGB_TO_LINEAR[0].to_bits(), 0.0f32.to_bits());
        assert_eq!(SRGB_TO_LINEAR[255].to_bits(), 1.0f32.to_bits());
    }

    /// Single-level sRGB batches match the scalar reference for POT/NPOT, both filters, all
    /// wraps, mixed filters, and partial active masks.
    #[test]
    fn srgb_single_level_batch_matches_per_quad_reference() {
        let us: [[f32; 4]; 4] = [
            [-1.25, -0.0, 0.13, 0.5],
            [0.87, 1.0, 2.3, 0.0],
            [-0.7, 0.25, 1.0, 0.75],
            [0.5, 0.125, 0.875, 0.3333],
        ];
        let vs: [[f32; 4]; 4] = [
            [0.21, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.25, 0.5, 0.75, 0.125],
        ];
        let (u, v) = (lanes16(&us), lanes16(&vs));
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        let filters = [
            (FilterMode::Nearest, FilterMode::Nearest),
            (FilterMode::Linear, FilterMode::Linear),
            (FilterMode::Nearest, FilterMode::Linear),
            (FilterMode::Linear, FilterMode::Nearest),
        ];
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
            Lane4::zero(),
            Lane4::all_ones(),
        ]);
        for &(w, h) in &[(4u32, 4u32), (3, 5), (1, 1)] {
            let tex = srgb_gradient(w, h, TexFormat::Srgb8Alpha8);
            for &(min_filter, mag_filter) in &filters {
                for &wrap_s in &wraps {
                    for &wrap_t in &wraps {
                        let state = SamplerState {
                            min_filter,
                            mag_filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        let mut out = [Lane16::splat_f32(9.0); 4];
                        bound.sample_2d_16(0, &u, &v, &active, &mut out);
                        for q in 0..4 {
                            let want = if active.0[q].any_true() {
                                bound.sample_2d(0, u.0[q], v.0[q])
                            } else {
                                [Lane4::zero(); 4]
                            };
                            for c in 0..4 {
                                assert_eq!(
                                    out[c].0[q].to_bits(),
                                    want[c].to_bits(),
                                    "{w}x{h} {min_filter:?}/{mag_filter:?} \
                                     {wrap_s:?}/{wrap_t:?} q{q} c{c}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Constant-V sRGB strips reuse decoded columns across quads and still match each
    /// quad's scalar reference bit for bit, including fallback quads.
    #[test]
    fn srgb_row_hoisted_cache_matches_per_quad_reference() {
        let tex = srgb_gradient(8, 8, TexFormat::Srgb8Alpha8);
        let v = Lane16::splat_f32(0.34375);
        let u = Lane16([
            Lane4::from_f32s(0.08, 0.10, 0.08, 0.10),
            Lane4::from_f32s(0.18, 0.19, 0.18, 0.19),
            Lane4::from_f32s(0.20, 0.22, 0.20, 0.22),
            Lane4::from_f32s(0.20, 0.22, 0.20, 0.22),
        ]);
        let wraps = [
            (WrapMode::ClampToEdge, WrapMode::ClampToEdge),
            (WrapMode::Repeat, WrapMode::Repeat),
        ];
        for &(wrap_s, wrap_t) in &wraps {
            let state = SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::None,
                wrap_s,
                wrap_t,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let mut out = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut out);
            for q in 0..4 {
                let want = bound.sample_2d(0, u.0[q], v.0[q]);
                for c in 0..4 {
                    assert_eq!(
                        out[c].0[q].to_bits(),
                        want[c].to_bits(),
                        "{wrap_s:?}/{wrap_t:?} q{q} c{c}"
                    );
                }
            }
        }
    }

    /// Mipmapped and explicit-LOD sRGB batches match the scalar per-quad reference bit for
    /// bit, including divergent per-quad levels, POT/NPOT chains, and NaN/Inf coordinates.
    #[test]
    fn srgb_mip_and_lod_batches_match_per_quad_reference() {
        let active = Lane16::all_ones();
        let coord_sets = [
            (
                [
                    [0.13, 0.37, 0.61, 0.89],
                    [0.02, 0.51, 0.99, 0.25],
                    [-1.2, 1.7, 2.5, -3.9],
                    [0.5, 0.5, 0.5, 0.5],
                ],
                [
                    [0.21, 0.43, 0.67, 0.93],
                    [0.99, 0.01, 0.5, 0.75],
                    [1.3, -2.1, 0.0, 4.4],
                    [0.5, 0.5, 0.5, 0.5],
                ],
            ),
            // One texel, two texel, four texel and eight texel steps: divergent mip levels.
            (
                [
                    [0.0, 0.125, 0.0, 0.125],
                    [0.0, 0.25, 0.0, 0.25],
                    [0.0, 0.5, 0.0, 0.5],
                    [0.0, 1.0, 0.0, 1.0],
                ],
                [
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                ],
            ),
            (
                [
                    [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25],
                    [0.25; 4],
                    [0.0, 0.125, 0.0, 0.125],
                    [0.13, 0.37, 0.61, 0.89],
                ],
                [
                    [0.25; 4],
                    [0.13, 0.37, 0.61, 0.89],
                    [0.0, 0.0, 0.25, 0.25],
                    [0.21, 0.43, 0.67, 0.93],
                ],
            ),
        ];
        let lods = [
            Lane16([
                Lane4::from_f32s(0.2, 0.8, 0.2, 0.8),
                Lane4::from_f32s(1.2, 1.8, 1.2, 1.8),
                Lane4::from_f32s(2.2, 2.8, 2.2, 2.8),
                Lane4::splat_f32(0.0),
            ]),
            Lane16::splat_f32(1.3),
            Lane16::splat_f32(2.0),
            Lane16::zero(),
        ];
        let wraps = [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ];
        let filters = [
            (FilterMode::Nearest, FilterMode::Nearest),
            (FilterMode::Linear, FilterMode::Linear),
            (FilterMode::Nearest, FilterMode::Linear),
            (FilterMode::Linear, FilterMode::Nearest),
        ];
        for &(w, h) in &[(8u32, 8u32), (5, 3)] {
            let mut tex = srgb_gradient(w, h, TexFormat::Srgb8Alpha8);
            tex.generate_mipmaps();
            for mip in [MipFilterMode::Nearest, MipFilterMode::Linear] {
                for &(min_filter, mag_filter) in &filters {
                    for &wrap in &wraps {
                        let state = SamplerState {
                            min_filter,
                            mag_filter,
                            mip_filter: mip,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        for (ci, &(us, vs)) in coord_sets.iter().enumerate() {
                            let (u, v) = (lanes16(&us), lanes16(&vs));
                            let mut batch = [Lane16::zero(); 4];
                            bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                            for q in 0..4 {
                                let want = bound.sample_2d(0, u.0[q], v.0[q]);
                                for c in 0..4 {
                                    assert_eq!(
                                        batch[c].0[q].to_bits(),
                                        want[c].to_bits(),
                                        "mip {w}x{h} {mip:?} {min_filter:?}/{mag_filter:?} \
                                         {wrap:?} set {ci} q{q} c{c}"
                                    );
                                }
                            }
                            for (li, lod) in lods.iter().enumerate() {
                                let mut batch_lod = [Lane16::zero(); 4];
                                bound.sample_2d_lod_16(0, &u, &v, lod, &active, &mut batch_lod);
                                for q in 0..4 {
                                    let want = bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]);
                                    for c in 0..4 {
                                        assert_eq!(
                                            batch_lod[c].0[q].to_bits(),
                                            want[c].to_bits(),
                                            "lod {w}x{h} {mip:?} \
                                             {min_filter:?}/{mag_filter:?} {wrap:?} \
                                             set {ci} lod {li} q{q} c{c}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Batched sRGB `texelFetch` matches the per-quad `Texture::texel_fetch_2d` reference.
    #[test]
    fn texel_fetch_2d_16_srgb_matches_per_quad_reference() {
        let mut tex = srgb_gradient(5, 3, TexFormat::Srgb8Alpha8);
        tex.generate_mipmaps();
        let xs: [[f32; 4]; 4] = [
            [0.0, 4.0, -1.0, 2.9],
            [5.0, 1.5, 2.0, 0.0],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 3.0],
            [2.0, 2.0, 2.0, 2.0],
        ];
        let ys: [[f32; 4]; 4] = [
            [0.0, 2.0, 1.0, 1.0],
            [0.0, 1.0, 3.0, 2.0],
            [0.0, 0.0, 0.0, 2.0],
            [0.0, 1.0, 2.0, 0.0],
        ];
        let (x, y) = (lanes16(&xs), lanes16(&ys));
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
            Lane4::all_ones(),
            Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
        ]);
        for lod in [Lane16::zero(), Lane16::splat_f32(1.0)] {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, SamplerState::default()));
            let mut out = [Lane16::splat_f32(9.0); 4];
            bound.texel_fetch_2d_16(0, &x, &y, &lod, &active, &mut out);
            for q in 0..4 {
                let want = if active.0[q].any_true() {
                    bound.texel_fetch_2d(0, x.0[q], y.0[q], lod.0[q])
                } else {
                    [Lane4::zero(); 4]
                };
                for c in 0..4 {
                    assert_eq!(
                        out[c].0[q].to_bits(),
                        want[c].to_bits(),
                        "lod {:?} q{q} c{c}",
                        lod.0[q].to_f32s()
                    );
                }
            }
        }
    }

    /// `SRGB8` forces alpha to 1, `SRGB8_ALPHA8` keeps alpha linear, sRGB decodes before
    /// bilinear lerp, and linear `RGBA8` stays on its unchanged byte-space kernel.
    #[test]
    fn srgb_vs_linear_filters_decode_before_blend_and_keep_alpha_linear() {
        // A 2x1 row: texel 0 is black, texel 1 is 128 grey with alpha 64.
        let rgb = vec![0u8, 0, 0, 128, 128, 128];
        let rgba = vec![0u8, 0, 0, 255, 128, 128, 128, 64];
        let mut srgb_rgb = Texture::new(TextureTarget::Tex2D);
        srgb_rgb
            .upload_2d(
                0,
                0,
                2,
                1,
                TexFormat::Srgb8,
                TexDataType::UnsignedByte,
                Some(&rgb),
                UnpackParams::default(),
            )
            .expect("srgb8 upload");
        let mut srgb_rgba = Texture::new(TextureTarget::Tex2D);
        srgb_rgba
            .upload_2d(
                0,
                0,
                2,
                1,
                TexFormat::Srgb8Alpha8,
                TexDataType::UnsignedByte,
                Some(&rgba),
                UnpackParams::default(),
            )
            .expect("srgb8_alpha8 upload");
        let linear = upload_rgba8(2, 1, &rgba);
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let u = Lane16::splat_f32(0.5);
        let v = Lane16::splat_f32(0.0);
        let active = Lane16::all_ones();
        let sample_batch = |tex: &Texture| {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, tex, state));
            let mut out = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &active, &mut out);
            let want = bound.sample_2d(0, u.0[0], v.0[0]);
            for c in 0..4 {
                assert_eq!(out[c].0[0].to_bits(), want[c].to_bits(), "channel {c}");
            }
            quad0(&out)
        };
        let srgb8 = sample_batch(&srgb_rgb);
        let srgb8a8 = sample_batch(&srgb_rgba);
        let lin = sample_batch(&linear);
        let half_linear = SRGB_TO_LINEAR[128] * 0.5;
        assert!(
            (srgb8[0] - half_linear).abs() < 1e-6,
            "sRGB8 red {}",
            srgb8[0]
        );
        assert!(
            (srgb8a8[0] - half_linear).abs() < 1e-6,
            "sRGB8_ALPHA8 red {}",
            srgb8a8[0]
        );
        assert_eq!(srgb8[3], 1.0, "SRGB8 forces alpha to 1");
        // Alpha blends linearly between 1.0 and 64/255, not through the sRGB LUT.
        let alpha_blend = 1.0 + (64.0f32 * INV_255 - 1.0) * 0.5;
        assert!(
            (srgb8a8[3] - alpha_blend).abs() < 1e-6,
            "sRGB alpha linear {}",
            srgb8a8[3]
        );
        assert!(
            (lin[3] - alpha_blend).abs() < 1e-4,
            "linear alpha blend {}",
            lin[3]
        );
        assert!(
            (lin[0] - 64.0 / 255.0).abs() < 1e-6,
            "linear byte-space blend {}",
            lin[0]
        );
        assert!(
            (srgb8a8[0] - lin[0]).abs() > 0.1,
            "sRGB must decode before lerp: {} vs {}",
            srgb8a8[0],
            lin[0]
        );
        // Negative control: the sRGB decode of 128 is not its linear byte value.
        assert_ne!(
            SRGB_TO_LINEAR[128].to_bits(),
            (128.0f32 * INV_255).to_bits()
        );
    }

    /// `v_rows_uniform` accepts only constant-V row layouts and rejects every variant.
    #[test]
    fn v_rows_uniform_accepts_only_constant_v_strips() {
        let vq = Lane4::from_f32s(0.25, 0.25, 0.75, 0.75);
        let uniform = Lane16([vq; 4]);
        assert!(v_rows_uniform(&uniform));
        let mut split_row = uniform;
        split_row.0[0] = Lane4::from_f32s(0.25, 0.5, 0.75, 0.75);
        assert!(!v_rows_uniform(&split_row));
        let mut split_quad = uniform;
        split_quad.0[2] = Lane4::from_f32s(0.25, 0.25, 0.5, 0.5);
        assert!(!v_rows_uniform(&split_quad));
        // Negative control: a signed-zero bit difference is not bit-identical.
        let mut signed_zero = uniform;
        signed_zero.0[0] = Lane4::from_f32s(-0.0, -0.0, 0.75, 0.75);
        assert!(!v_rows_uniform(&signed_zero));
    }

    /// `v_all_equal` and `u_pairs_uniform_q0` accept only their exact strip layouts.
    #[test]
    fn v_all_equal_and_u_pairs_uniform_q0_reject_near_variants() {
        let vq = Lane4::from_f32s(0.25, 0.25, 0.25, 0.25);
        let uniform = Lane16([vq; 4]);
        assert!(v_all_equal(&uniform));
        let mut split_quad = uniform;
        split_quad.0[1] = Lane4::from_f32s(0.25, 0.25, 0.5, 0.5);
        assert!(!v_all_equal(&split_quad));
        let mut signed_zero = uniform;
        signed_zero.0[0] = Lane4::from_f32s(-0.25, 0.25, 0.25, 0.25);
        assert!(!v_all_equal(&signed_zero));
        let mut last_lane = uniform;
        last_lane.0[3] = Lane4::from_f32s(0.25, 0.25, 0.25, 0.5);
        assert!(!v_all_equal(&last_lane));

        let up = Lane16([Lane4::from_f32s(0.1, 0.3, 0.1, 0.3); 4]);
        assert!(u_pairs_uniform_q0(&up));
        let mut split = up;
        split.0[0] = Lane4::from_f32s(0.1, 0.3, 0.1, 0.5);
        assert!(!u_pairs_uniform_q0(&split));
        let mut vrs = up;
        vrs.0[0] = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
        assert!(!u_pairs_uniform_q0(&vrs));
        let mut signed_u = up;
        signed_u.0[0] = Lane4::from_f32s(-0.0, 0.3, 0.0, 0.3);
        assert!(!u_pairs_uniform_q0(&signed_u));
    }

    /// Constant-V row-hoisted POT batches must match the generic kernels bit for bit.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn row_hoisted_pot_batches_match_generic_bit_exact() {
        #[allow(clippy::too_many_arguments)]
        fn check_packed<const XR: bool, const YR: bool>(
            pix: &[[u8; 4]],
            xb: i32,
            yb: i32,
            w_shift: u32,
            x_size: Lane4,
            y_size: Lane4,
            u: &Lane16,
            v: &Lane16,
            qm: u8,
            alpha_mask: v128,
            out: &mut [[u8; 4]; 16],
        ) -> bool {
            sample_u8_packed_pot_4quads_plain::<XR, YR>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, alpha_mask, out,
            )
        }
        #[allow(clippy::too_many_arguments)]
        fn check_packed_generic<const XR: bool, const YR: bool>(
            pix: &[[u8; 4]],
            xb: i32,
            yb: i32,
            w_shift: u32,
            x_size: Lane4,
            y_size: Lane4,
            u: &Lane16,
            v: &Lane16,
            qm: u8,
            alpha_mask: v128,
            out: &mut [[u8; 4]; 16],
        ) -> bool {
            sample_u8_packed_pot_4quads_generic::<XR, YR>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, alpha_mask, out,
            )
        }
        let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
        let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
        let u_close = Lane16([
            Lane4::from_f32s(0.5, 0.51, 0.5, 0.51),
            Lane4::from_f32s(0.52, 0.53, 0.52, 0.53),
            Lane4::from_f32s(0.999, 0.998, 0.999, 0.998),
            Lane4::from_f32s(-0.01, -0.02, -0.01, -0.02),
        ]);
        let vq = Lane4::from_f32s(0.125, 0.125, 0.875, 0.875);
        let v = Lane16([vq; 4]);
        let v_close = Lane16([Lane4::from_f32s(0.5, 0.5, 0.51, 0.51); 4]);
        let mut v_non = v;
        v_non.0[2] = Lane4::from_f32s(0.25, 0.25, 0.5, 0.5);
        let v_huge = Lane16([Lane4::splat_f32(1e30); 4]);
        let alpha_mask = i32x4_shl(i32x4_splat(0xFF), 24);
        for &(w, h) in &[(1u32, 1u32), (2, 2), (4, 4), (8, 2), (2, 8), (16, 16)] {
            let mut pixels = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    pixels.push([
                        (x * 37 + y * 11) as u8,
                        (y * 53 + x * 7) as u8,
                        (x * y) as u8,
                        (255 - x * 3) as u8,
                    ]);
                }
            }
            let pix = pixels.as_slice();
            let (xb, yb) = (w as i32 - 1, h as i32 - 1);
            let (x_size, y_size) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
            let w_shift = w.trailing_zeros();
            for &xr in &[false, true] {
                for &yr in &[false, true] {
                    for qm in [0xFu8, 0b0101] {
                        for (name, uu, vv) in [
                            ("uniform", &u, &v),
                            ("nonuniform", &u, &v_non),
                            ("close", &u_close, &v_close),
                        ] {
                            let (mut got_pk, mut want_pk) = ([[0u8; 4]; 16], [[0u8; 4]; 16]);
                            let ok = match (xr, yr) {
                                (false, false) => {
                                    let c = check_packed::<false, false>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut got_pk,
                                    );
                                    let d = check_packed_generic::<false, false>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut want_pk,
                                    );
                                    c && d
                                }
                                (false, true) => {
                                    let c = check_packed::<false, true>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut got_pk,
                                    );
                                    let d = check_packed_generic::<false, true>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut want_pk,
                                    );
                                    c && d
                                }
                                (true, false) => {
                                    let c = check_packed::<true, false>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut got_pk,
                                    );
                                    let d = check_packed_generic::<true, false>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut want_pk,
                                    );
                                    c && d
                                }
                                (true, true) => {
                                    let c = check_packed::<true, true>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut got_pk,
                                    );
                                    let d = check_packed_generic::<true, true>(
                                        pix,
                                        xb,
                                        yb,
                                        w_shift,
                                        x_size,
                                        y_size,
                                        uu,
                                        vv,
                                        qm,
                                        alpha_mask,
                                        &mut want_pk,
                                    );
                                    c && d
                                }
                            };
                            assert!(ok, "{w}x{h} xr={xr} yr={yr} qm={qm:#x} {name}");
                            assert_eq!(
                                got_pk, want_pk,
                                "{w}x{h} xr={xr} yr={yr} qm={qm:#x} {name} packed",
                            );
                        }
                    }
                }
            }
        }
        // Negative control: a huge uniform V leaves the packed path on its false contract.
        let pix = [[1u8, 2, 3, 4]; 16];
        let mut out_pk = [[0u8; 4]; 16];
        assert!(!check_packed::<false, false>(
            &pix,
            3,
            3,
            2,
            Lane4::splat_f32(4.0),
            Lane4::splat_f32(4.0),
            &u,
            &v_huge,
            0xF,
            alpha_mask,
            &mut out_pk,
        ));
    }
}
