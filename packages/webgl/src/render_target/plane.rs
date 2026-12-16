// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::state::Rect;

/// Converts a normalized `f32` channel to an 8-bit value with rounding.
#[inline(always)]
pub(super) fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Exact linear -> sRGB transfer function (IEC 61966-2-1), unclamped.
#[inline(always)]
fn srgb_encode(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Rounds one linear channel to its sRGB-encoded byte, clamping the result.
#[inline(always)]
fn to_u8_srgb(v: f32) -> u8 {
    to_u8(srgb_encode(v))
}

/// Packs linear RGBA into sRGB bytes: RGB encoded, alpha linear.
#[cold]
#[inline(never)]
pub(super) fn srgb_pack(rgba: [f32; 4]) -> [u8; 4] {
    [
        to_u8_srgb(rgba[0]),
        to_u8_srgb(rgba[1]),
        to_u8_srgb(rgba[2]),
        to_u8(rgba[3]),
    ]
}

/// 256-entry IEEE sRGB -> linear table, built once on first use.
static SRGB_TO_LINEAR: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();

/// Decodes one sRGB byte to linear light through the shared table.
#[inline(always)]
pub(super) fn srgb_decode(b: u8) -> f32 {
    let table = SRGB_TO_LINEAR.get_or_init(|| {
        core::array::from_fn(|i| {
            let c = i as f32 / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    table[b as usize]
}

/// Number of `channels`-wide elements in a `w * h` plane, saturating on overflow.
pub(super) fn plane_len(w: u32, h: u32, channels: usize) -> usize {
    (w as usize)
        .saturating_mul(h as usize)
        .saturating_mul(channels)
}

/// RGBA8 bytes of one color plane, either linear or sRGB-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba8Bytes {
    /// Packed RGBA bytes, four per texel, in target row order.
    pub bytes: Vec<u8>,
    /// True when `bytes` hold sRGB-encoded RGB; alpha stays linear in both encodings.
    pub srgb: bool,
}

impl Rgba8Bytes {
    /// Allocates a zeroed plane with the requested encoding.
    pub fn new(width: u32, height: u32, srgb: bool) -> Self {
        Self {
            bytes: vec![0; plane_len(width, height, 4)],
            srgb,
        }
    }

    /// Packed RGBA bytes, in the order the target stores them.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reallocates to `width` x `height`, keeping the encoding and zeroing the contents.
    pub fn reset(&mut self, width: u32, height: u32) {
        self.bytes.clear();
        self.bytes.resize(plane_len(width, height, 4), 0);
    }
}

impl core::ops::Deref for Rgba8Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl core::ops::DerefMut for Rgba8Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

/// One color attachment plane: normalized 8-bit, sRGB-encoded 8-bit, or unclamped f32 RGBA.
#[derive(Clone, Debug)]
pub enum ColorPlane {
    Rgba8(Rgba8Bytes),
    Rgba32F(Vec<f32>),
}

impl ColorPlane {
    pub fn new_rgba8(w: u32, h: u32) -> Self {
        Self::Rgba8(Rgba8Bytes::new(w, h, false))
    }

    pub fn new_srgb8_alpha8(w: u32, h: u32) -> Self {
        Self::Rgba8(Rgba8Bytes::new(w, h, true))
    }

    pub fn new_rgba32f(w: u32, h: u32) -> Self {
        Self::Rgba32F(vec![0.0; plane_len(w, h, 4)])
    }

    pub fn byte_size(&self) -> usize {
        match self {
            Self::Rgba8(v) => v.len(),
            Self::Rgba32F(v) => v.len() * core::mem::size_of::<f32>(),
        }
    }

    /// Storage format of this plane.
    pub fn format(&self) -> ColorFormat {
        match self {
            Self::Rgba8(px) if px.srgb => ColorFormat::Srgb8Alpha8,
            Self::Rgba8(_) => ColorFormat::Rgba8,
            Self::Rgba32F(_) => ColorFormat::Rgba32F,
        }
    }

    #[inline(always)]
    pub fn read_rgba(&self, pixel_idx: usize) -> [f32; 4] {
        let base = pixel_idx * 4;
        match self {
            // An sRGB plane decodes RGB to linear light; alpha is always linear.
            Self::Rgba8(px) if px.srgb => {
                let Some(v) = px.bytes.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[u8; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [
                    srgb_decode(v[0]),
                    srgb_decode(v[1]),
                    srgb_decode(v[2]),
                    v[3] as f32 / 255.0,
                ]
            }
            Self::Rgba8(px) => {
                let Some(v) = px.bytes.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[u8; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [
                    v[0] as f32 / 255.0,
                    v[1] as f32 / 255.0,
                    v[2] as f32 / 255.0,
                    v[3] as f32 / 255.0,
                ]
            }
            Self::Rgba32F(v) => {
                let Some(v) = v.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[f32; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [v[0], v[1], v[2], v[3]]
            }
        }
    }

    #[inline(always)]
    pub fn write_rgba(&mut self, pixel_idx: usize, rgba: [f32; 4], color_mask: [bool; 4]) {
        let base = pixel_idx * 4;
        match self {
            // Linear RGB is encoded to sRGB before it reaches an sRGB plane.
            Self::Rgba8(px) if px.srgb => {
                if color_mask == [true; 4] {
                    let Some(dst) = px.bytes.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(srgb_pack(rgba)) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = px.bytes.get_mut(base + ch) {
                            *slot = if ch == 3 {
                                to_u8(rgba[3])
                            } else {
                                to_u8_srgb(rgba[ch])
                            };
                        }
                    }
                }
            }
            Self::Rgba8(px) => {
                if color_mask == [true; 4] {
                    let packed = rgba.map(to_u8);
                    let Some(dst) = px.bytes.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(packed) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = px.bytes.get_mut(base + ch) {
                            *slot = to_u8(rgba[ch]);
                        }
                    }
                }
            }
            Self::Rgba32F(v) => {
                if color_mask == [true; 4] {
                    let Some(dst) = v.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(rgba) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = v.get_mut(base + ch) {
                            *slot = rgba[ch];
                        }
                    }
                }
            }
        }
    }
}

/// Storage format of one color attachment plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFormat {
    Rgba8,
    /// sRGB-encoded RGB with linear alpha, stored as 4 bytes per texel.
    Srgb8Alpha8,
    Rgba32F,
}

impl ColorFormat {
    /// True for unclamped 32-bit float storage.
    pub fn is_float(self) -> bool {
        matches!(self, Self::Rgba32F)
    }

    /// Bytes per texel of one color plane.
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8 | Self::Srgb8Alpha8 => 4,
            Self::Rgba32F => 16,
        }
    }

    pub(super) fn allocate(self, width: u32, height: u32) -> ColorPlane {
        match self {
            Self::Rgba8 => ColorPlane::new_rgba8(width, height),
            Self::Srgb8Alpha8 => ColorPlane::new_srgb8_alpha8(width, height),
            Self::Rgba32F => ColorPlane::new_rgba32f(width, height),
        }
    }
}

/// Edge length, in pixels, of one tile in the clean-plane bitset.
pub const TILE_CLEAN_SIZE: usize = 32;

/// Per-plane 32x32 grid bitsets: a set bit means every pixel of that tile equals the
/// stored clear value, so a tile load can fill from it without reading the plane.
/// Any plane mutation must clear the bits of the tiles it touches.
#[derive(Clone, Debug, Default)]
pub struct TileClean {
    pub(super) tiles_x: usize,
    pub(super) tiles_y: usize,
    color0: Vec<u64>,
    pub(super) color0_val: [u8; 4],
    pub(super) color0_f32_val: [u32; 4],
    pub(super) color0_f32: bool,
    pub(super) depth: Vec<u64>,
    pub(super) depth_val: f32,
    pub(super) stencil: Vec<u64>,
    pub(super) stencil_val: u8,
    /// True while a whole-plane depth clear has not yet written the backing plane.
    pub(super) depth_deferred: bool,
    /// True while a whole-plane stencil clear has not yet written the backing plane.
    pub(super) stencil_deferred: bool,
}

impl TileClean {
    pub(super) fn grid(width: u32, height: u32) -> (usize, usize) {
        let tiles_x = (width as usize).div_ceil(TILE_CLEAN_SIZE);
        let tiles_y = (height as usize).div_ceil(TILE_CLEAN_SIZE);
        (tiles_x, tiles_y)
    }

    pub(super) fn words(tiles_x: usize, tiles_y: usize) -> usize {
        tiles_x.saturating_mul(tiles_y).div_ceil(64)
    }

    /// Rebuilds the bitset for a fresh target: each allocated plane holds its clear value.
    pub(super) fn reset(
        &mut self,
        width: u32,
        height: u32,
        color0: bool,
        depth: bool,
        stencil: bool,
    ) {
        *self = Self::fresh(width, height, color0, depth, stencil);
    }

    /// The bitset for a fresh target: each allocated plane holds its clear value.
    pub(super) fn fresh(width: u32, height: u32, color0: bool, depth: bool, stencil: bool) -> Self {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        let words = Self::words(tiles_x, tiles_y);
        Self {
            tiles_x,
            tiles_y,
            color0: Self::bits(words, color0),
            color0_val: [0; 4],
            color0_f32_val: [0; 4],
            color0_f32: false,
            depth: Self::bits(words, depth),
            depth_val: 1.0,
            stencil: Self::bits(words, stencil),
            stencil_val: 0,
            depth_deferred: false,
            stencil_deferred: false,
        }
    }

    fn bits(words: usize, clean: bool) -> Vec<u64> {
        if clean {
            vec![!0u64; words]
        } else {
            Vec::new()
        }
    }

    fn assign(bits: &mut Vec<u64>, words: usize, clean: bool) {
        bits.clear();
        if clean {
            bits.resize(words, !0u64);
        }
    }

    /// Marks every color tile clean at `val`, after a whole-plane clear.
    pub(super) fn set_color0_all(&mut self, width: u32, height: u32, val: [u8; 4]) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.color0_val = val;
        self.color0_f32 = false;
        Self::assign(&mut self.color0, Self::words(tiles_x, tiles_y), true);
    }

    /// Marks every color tile clean at the RGBA32F clear bits, after a whole-plane clear.
    pub(super) fn set_color0_all_f32(&mut self, width: u32, height: u32, bits: [u32; 4]) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.color0_f32_val = bits;
        self.color0_f32 = true;
        Self::assign(&mut self.color0, Self::words(tiles_x, tiles_y), true);
    }

    /// True when every color tile is still clean at `val`.
    pub(super) fn color0_all_clean_u8(&self, width: u32, height: u32, val: [u8; 4]) -> bool {
        !self.color0_f32 && self.color0_val == val && self.color0_all_clean(width, height)
    }

    /// True when every color tile is still clean at the RGBA32F clear bits.
    pub(super) fn color0_all_clean_f32(&self, width: u32, height: u32, bits: [u32; 4]) -> bool {
        self.color0_f32 && self.color0_f32_val == bits && self.color0_all_clean(width, height)
    }

    /// True when no tile of the color grid has been marked dirty.
    fn color0_all_clean(&self, width: u32, height: u32) -> bool {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        let words = Self::words(tiles_x, tiles_y);
        self.color0.len() == words && self.color0.iter().all(|word| *word == !0u64)
    }

    /// True when the bitset covers the grid and every tile is still clean.
    pub(super) fn all_clean(bits: &[u64], tiles_x: usize, tiles_y: usize) -> bool {
        let words = Self::words(tiles_x, tiles_y);
        bits.len() == words && bits.iter().all(|word| *word == !0u64)
    }

    /// Marks every depth tile clean at `val` (clamped to 0..1), after a whole-plane clear.
    pub(super) fn set_depth_all(&mut self, width: u32, height: u32, val: f32) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.depth_val = val.clamp(0.0, 1.0);
        Self::assign(&mut self.depth, Self::words(tiles_x, tiles_y), true);
    }

    /// Marks every stencil tile clean at `val`, after a whole-plane clear.
    pub(super) fn set_stencil_all(&mut self, width: u32, height: u32, val: u8) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.stencil_val = val;
        Self::assign(&mut self.stencil, Self::words(tiles_x, tiles_y), true);
    }

    fn get(bits: &[u64], tiles_x: usize, tx: usize, ty: usize) -> bool {
        let index = ty.saturating_mul(tiles_x).saturating_add(tx);
        bits.get(index / 64)
            .is_some_and(|word| (word >> (index % 64)) & 1 != 0)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the color clear value.
    pub fn is_color0_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.color0, self.tiles_x, tx, ty)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the depth clear value.
    pub fn is_depth_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.depth, self.tiles_x, tx, ty)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the stencil clear value.
    pub fn is_stencil_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.stencil, self.tiles_x, tx, ty)
    }

    fn mark(bits: &mut [u64], tiles_x: usize, tiles_y: usize, rect: Rect) {
        if tiles_x == 0 || tiles_y == 0 || rect.is_empty() {
            return;
        }
        let tx0 = (rect.x.max(0) as usize) / TILE_CLEAN_SIZE;
        let ty0 = (rect.y.max(0) as usize) / TILE_CLEAN_SIZE;
        let tx1 = (((rect.x + rect.w).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let ty1 = (((rect.y + rect.h).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let tx1 = tx1.min(tiles_x - 1);
        let ty1 = ty1.min(tiles_y - 1);
        if tx0 > tx1 || ty0 > ty1 {
            return;
        }
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let index = ty * tiles_x + tx;
                if let Some(word) = bits.get_mut(index / 64) {
                    *word &= !(1u64 << (index % 64));
                }
            }
        }
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_color0_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.color0, self.tiles_x, self.tiles_y, rect);
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_depth_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.depth, self.tiles_x, self.tiles_y, rect);
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_stencil_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.stencil, self.tiles_x, self.tiles_y, rect);
    }

    pub(super) fn invalidate_color0(&mut self) {
        self.color0.fill(0);
    }

    pub(super) fn invalidate_depth(&mut self) {
        self.depth.fill(0);
    }

    pub(super) fn invalidate_stencil(&mut self) {
        self.stencil.fill(0);
    }

    pub(super) fn invalidate_all(&mut self) {
        self.invalidate_color0();
        self.invalidate_depth();
        self.invalidate_stencil();
    }
}
