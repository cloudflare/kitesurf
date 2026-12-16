// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 32x32 tiled software rasterizer with early-Z, stencil, and 4-quad SIMD shading.
//! Screen space is top-down (row 0 is the top), so a WebGL CCW triangle has negative
//! signed area here. Triangles are normalized to positive area before edge functions
//! run, which makes the inside test `e >= 0` plus a top-left tie-break.

use crate::draw_state::{
    ClipPoly, ClipVertex, CullMode, DrawState, FrontFace, PrimitiveMode, CLIP_HEADER_FLOATS,
    MAX_CLIP_VERTS, MAX_VERTEX_FLOATS,
};
use crate::math::{Lane16, Lane4};
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use crate::math::trunc_i32_bounded_v128;
use crate::shader::ir::{
    builtin_id, frag_out, TextureSampler, TrivialFragment, MAX_MRT_OUTPUTS, MAX_OUTS,
    MAX_VARYING_SLOTS,
};
use crate::shader::vm::{FragmentBuiltins, ShaderVm};
use crate::shader::CompiledProgram;
use crate::target::{
    blend_rgba, stencil_test, stencil_write, BlendEquation, BlendFactor, BlendState, ColorFormat,
    ColorPlane, CompareFunc, Rect, RenderTarget, StencilFace, StencilOp,
};
use crate::texture::{CoarseLodSampler, Fast2DUnit};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_convert_u32x4, i16x8_add, i16x8_mul, i16x8_shuffle, i16x8_splat, i16x8_sub, i32x4,
    i32x4_extract_lane, i32x4_min, i32x4_shl, i32x4_shr, i32x4_splat, i8x16_shuffle,
    u16x8_extend_high_u8x16, u16x8_extend_low_u8x16, u16x8_min, u16x8_shr, u32x4_le, u32x4_max,
    u64x2, u8x16_narrow_i16x8, v128, v128_and, v128_or,
};

#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
))]
use core::arch::wasm32::i16x8_narrow_i32x4;

mod fast_kernels;

pub(crate) use self::fast_kernels::{NativeFragKernel, TapeAux};

/// Recognizes the fragment kernel, optionally allowing a tape carrying `discard`.
#[inline(never)]
pub(crate) fn recognize_fast_kernel(
    program: &CompiledProgram,
    writes_color: bool,
    allow_discard: bool,
) -> Option<NativeFragKernel> {
    if allow_discard {
        fast_kernels::recognize_opts(program, writes_color, true)
    } else {
        fast_kernels::recognize(program, writes_color)
    }
}

/// Tile edge length in pixels.
const TILE_SIZE: i32 = 32;
/// Quads (2x2 pixel blocks) accumulated into one 16-lane fragment batch.
const QUADS_PER_BATCH: usize = 4;
/// Fragment lanes per batch (`QUADS_PER_BATCH * 4`).
const LANES_PER_BATCH: usize = QUADS_PER_BATCH * 4;
/// Smallest positive clip `w` accepted by the projection; anything below is at infinity.
const MIN_CLIP_W: f32 = 1e-6;
/// Clip `w` the eye plane clips against, one `MIN_CLIP_W` above the rejection threshold so
/// f32 rounding in `lerp_vertex` cannot push a clipped vertex back behind it.
const EYE_CLIP_W: f32 = 2e-6;
/// Largest `gl_PointSize` the aliased point size range advertises, in pixels.
const MAX_POINT_SIZE: f32 = 64.0;
/// Widest supported line, matching the nine-entry dedupe window in `segment`.
const MAX_LINE_WIDTH_PX: i32 = 9;
/// Per-draw cap on shaded point quads and line fragments: 4M quads is 16M pixels,
/// 8x a full 1080p frame, so one draw cannot turn a huge vertex batch into a CPU bomb.
const MAX_POINT_LINE_QUADS_PER_DRAW: usize = 4_000_000;
/// Reusable zero color payload for depth/stencil-only commits.
const NO_COLORS: [[f32; 4]; MAX_MRT_OUTPUTS] = [[0.0; 4]; MAX_MRT_OUTPUTS];
/// Pixels per tile row (the tile cache's fixed stride).
const TILE_PIXELS: usize = (TILE_SIZE as usize) * (TILE_SIZE as usize);
/// Row stride of the tile cache in pixels.
const TILE_STRIDE: usize = TILE_SIZE as usize;
/// Mask that folds a tile-local pixel index into `0..TILE_PIXELS` with no bounds check.
const TILE_MASK: usize = TILE_PIXELS - 1;
/// Mask that folds a quad slot index into `0..QUADS_PER_BATCH` with no bounds check.
const QUAD_MASK: usize = QUADS_PER_BATCH - 1;
/// Quads packed into one 16-lane batch by 2x2 variable-rate shading: one centre sample per
/// lane instead of one pixel per lane.
const VRS_QUADS: usize = LANES_PER_BATCH;
/// Maximum quad columns one tile can touch for the affine strip column scratch: 32 pixels
/// on a quad grid starting one pixel before an odd tile origin.
const AFFINE_COLS: usize = 18;
/// Intersects the covered and early-Z bytes of one packed VRS quad mask.
#[inline(always)]
fn vrs_mask_ok(pair: u16) -> u32 {
    u32::from((pair & (pair >> 8)) & 0xFF)
}
/// Clipped box span one axis needs before the 4x4 super-quad packing beats the per-quad walk.
/// A 4x4 super-quad pushes four lanes for sixteen pixels, so it only amortizes when the
/// triangle fills most of a tile across. Measured on the occluded Aquarium frame, spans of 6,
/// 8 and 12 were 1.2-1.3x slower than exact; three quarters of a tile is 1.1x faster.
const VRS_COARSE_SPAN: i32 = TILE_SIZE * 3 / 4;
/// Clipped box span both axes need before the coarse walk is considered at all: two super-quads.
const VRS_COARSE_MIN: i32 = 8;
/// `builtin_id::*` bits that read `gl_FragCoord`, which a quad-centre sample cannot reproduce.
const FRAG_COORD_MASK: u16 = (1 << builtin_id::FRAG_COORD_X)
    | (1 << builtin_id::FRAG_COORD_Y)
    | (1 << builtin_id::FRAG_COORD_Z)
    | (1 << builtin_id::FRAG_COORD_W);
/// `builtin_id::*` bits that fill the per-quad `gl_FragCoord.xy` slots.
const FRAG_COORD_XY_MASK: u16 = (1 << builtin_id::FRAG_COORD_X) | (1 << builtin_id::FRAG_COORD_Y);
/// `builtin_id::*` bit that fills the per-quad `gl_FragCoord.w` slot.
const FRAG_COORD_W_MASK: u16 = 1 << builtin_id::FRAG_COORD_W;
/// Relative edge margin proving a tile corner is strictly inside despite f32 rounding.
const EDGE_INTERIOR_MARGIN: f32 = 1e-4;
/// Largest triangle count sorted with insertion sort; larger sets use 4-pass radix sort.
const SORT_INSERTION_MAX: usize = 48;
/// Per-triangle sort scratch bytes: one `u64` entry in each ping-pong buffer.
const SORT_BYTES_PER_TRI: usize = 2 * core::mem::size_of::<u64>();

/// Which planes one tile borrows from the target, so untouched pixels survive.
#[derive(Clone, Copy, Default)]
struct CachePlan {
    color: bool,
    depth_load: bool,
    depth_store: bool,
    stencil_load: bool,
    stencil_store: bool,
}

/// Pre-splatted coarse-VRS edge and depth constants, refreshed once per triangle.
struct VrsConsts {
    ea: [Lane4; 3],
    eb: [Lane4; 3],
    ec: [Lane4; 3],
    eth: [Lane4; 3],
    zc: [Lane4; 3],
    inv_area: Lane4,
}

impl Default for VrsConsts {
    fn default() -> Self {
        Self {
            ea: [Lane4::zero(); 3],
            eb: [Lane4::zero(); 3],
            ec: [Lane4::zero(); 3],
            eth: [Lane4::zero(); 3],
            zc: [Lane4::zero(); 3],
            inv_area: Lane4::zero(),
        }
    }
}

/// Per-tile Hi-Z coverage written by the current triangle and running max depth.
struct HizState {
    written: [u64; 16],
    written_z: [f32; 16],
    tri_blocks: u16,
    tainted: bool,
}

impl Default for HizState {
    fn default() -> Self {
        Self {
            written: [0; 16],
            written_z: [0.0; 16],
            tri_blocks: 0,
            tainted: false,
        }
    }
}

/// L1-resident 32x32 tile: 4 KB color, 4 KB depth, 1 KB stencil.
/// Color is stored one packed pixel per element so a fragment write is a single store.
#[repr(C, align(64))]
struct TileCache {
    color: [[u8; 4]; TILE_PIXELS],
    depth: [f32; TILE_PIXELS],
    stencil: [u8; TILE_PIXELS],
    /// Bit `r` marks tile-local row `r` as modified since this tile was loaded.
    dirty_color: u32,
    dirty_depth: u32,
    dirty_stencil: u32,
    /// Bit `r` marks tile-local row `r` as holding valid color pixels in `color`.
    loaded_color: u32,
    /// Conservative max depth per 8x8 sub-block, indexed `(by << 2) | bx`.
    hiz_max: [f32; 16],
    /// True when `hiz_max` bounds the depth of every row this draw scans.
    hiz_valid: bool,
    /// True when `hiz_max` bounds all 16 blocks of the whole tile, so it can be persisted.
    hiz_full: bool,
    /// True when the loaded depth rows still hold the target's clear depth value.
    depth_clean: bool,
    /// Test-only: forces `hiz_max` to `0.0` after a load to prove the reject is load-bearing.
    #[cfg(test)]
    corrupt_hiz: bool,
    /// Test-only: 8x8 quads the Hi-Z bound skipped, proving the reject path ran.
    #[cfg(test)]
    hiz_skips: usize,
}

impl Default for TileCache {
    fn default() -> Self {
        Self {
            color: [[0; 4]; TILE_PIXELS],
            depth: core::array::from_fn(|_| 1.0),
            stencil: [0; TILE_PIXELS],
            dirty_color: 0,
            dirty_depth: 0,
            dirty_stencil: 0,
            loaded_color: 0,
            hiz_max: [1.0; 16],
            hiz_valid: false,
            hiz_full: false,
            depth_clean: false,
            #[cfg(test)]
            corrupt_hiz: false,
            #[cfg(test)]
            hiz_skips: 0,
        }
    }
}

/// Single-bit row mask of a tile-local pixel index.
#[inline(always)]
fn row_mask(idx: usize) -> u32 {
    1u32 << ((idx / TILE_STRIDE) & (TILE_SIZE as usize - 1))
}

/// Bit-per-row mask for the tile-local rows `[lo, hi)`, clamped to the tile.
#[inline(always)]
fn row_range_mask(lo: usize, hi: usize) -> u32 {
    let lo = lo.min(TILE_SIZE as usize);
    let hi = hi.min(TILE_SIZE as usize);
    if lo >= hi {
        return 0;
    }
    let upper = if hi >= TILE_SIZE as usize {
        !0u32
    } else {
        (1u32 << hi) - 1
    };
    let lower = if lo == 0 { 0 } else { (1u32 << lo) - 1 };
    upper & !lower
}

/// Tile-local rows touched by quad lanes in `qm`, tolerating an out-of-tile first row.
#[inline(always)]
fn quad_row_mask(py0: i32, tile_y: i32, qm: u32) -> u32 {
    let r0 = (py0 - tile_y) as u32;
    let r1 = r0.wrapping_add(1);
    let b0 = u32::from(r0 < TILE_SIZE as u32) << (r0 & 31);
    let b1 = u32::from(r1 < TILE_SIZE as u32) << (r1 & 31);
    let m0 = 0u32.wrapping_sub(u32::from(qm & 0b0011 != 0));
    let m1 = 0u32.wrapping_sub(u32::from(qm & 0b1100 != 0));
    (b0 & m0) | (b1 & m1)
}

/// One lane of a quad vector, selected without a dynamically indexed array.
#[inline(always)]
fn lane_of(v: Lane4, lane: usize) -> f32 {
    let f = v.to_f32s();
    match lane & 3 {
        0 => f[0],
        1 => f[1],
        2 => f[2],
        _ => f[3],
    }
}

/// One lane of a 16-lane vector, selected without a dynamically indexed array.
#[inline(always)]
fn lane16_of(v: &Lane16, lane: usize) -> f32 {
    let quad = match (lane >> 2) & 3 {
        0 => v.0[0],
        1 => v.0[1],
        2 => v.0[2],
        _ => v.0[3],
    };
    lane_of(quad, lane)
}

impl TileCache {
    /// Forgets which rows the previous tile dirtied, before the next tile loads.
    #[inline(always)]
    fn reset_dirty(&mut self) {
        self.dirty_color = 0;
        self.dirty_depth = 0;
        self.dirty_stencil = 0;
        self.loaded_color = 0;
        self.hiz_valid = false;
        self.hiz_full = false;
        self.depth_clean = false;
        #[cfg(test)]
        {
            self.hiz_skips = 0;
        }
    }

    #[inline(always)]
    fn mark_color(&mut self, idx: usize) {
        self.dirty_color |= row_mask(idx);
    }

    #[inline(always)]
    fn mark_depth(&mut self, idx: usize) {
        self.dirty_depth |= row_mask(idx);
    }

    #[inline(always)]
    fn mark_stencil(&mut self, idx: usize) {
        self.dirty_stencil |= row_mask(idx);
    }

    /// Marks both rows of a 2x2 quad whose top-left pixel index is `idx`.
    #[inline(always)]
    fn mark_color_quad(&mut self, idx: usize) {
        self.dirty_color |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
    }

    /// Marks both rows of a 2x2 quad whose top-left pixel index is `idx`.
    #[inline(always)]
    fn mark_depth_quad(&mut self, idx: usize) {
        self.dirty_depth |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
    }
}

/// Rounds a normalized channel to 8 bits exactly like `ColorPlane::write_rgba`.
#[inline(always)]
fn pack_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Correctly rounded `x / 255` for the `0..=255` destination bytes, with no divider: `1/255`
/// is not representable, so the reciprocal multiply is corrected by its exact residual, and
/// the two fused multiply-adds land on the same f32 as `x / 255.0` for every byte value.
#[cfg(not(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
)))]
#[inline(always)]
fn div_255(x: Lane4) -> Lane4 {
    let recip = Lane4::splat_f32(1.0 / 255.0);
    let approx = x.mul(recip);
    let residual = approx.neg_mul_add(Lane4::splat_f32(255.0), x);
    residual.mul_add(recip, approx)
}

/// Without `+relaxed-simd` there is no fused multiply-add, so the residual is not exact and
/// the divider is the only correctly rounded form.
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
))]
#[inline(always)]
fn div_255(x: Lane4) -> Lane4 {
    x.div(Lane4::splat_f32(255.0))
}

/// The lane the bounded trunc is allowed to see: `pack_u8`'s clamp with NaN mapped to 0 by
/// an explicit select, because `pmin`/`pmax` may keep either operand for a NaN (V8 keeps the
/// NaN in both orders, the host fallback the first). Only `+relaxed-simd` needs it; the
/// saturating trunc handles NaN and both infinities by itself.
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    target_feature = "relaxed-simd"
))]
#[inline(always)]
fn clamp_u8_lanes(v: Lane4) -> Lane4 {
    let c = Lane4::select(v.ne(v), Lane4::zero(), v);
    c.max(Lane4::zero()).min(Lane4::splat_f32(1.0))
}

/// Four channels as the `0..=255` integers `pack_u8` produces, NaN and the infinities
/// included. Under `+relaxed-simd` the clamp above keeps the bounded trunc exact, and its
/// product lands in `0.5..=255.5`; without it the saturating trunc needs no clamp at all.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_u8_lanes(v: Lane4) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    let v = clamp_u8_lanes(v);
    let scaled = v.mul(Lane4::splat_f32(255.0)).add(Lane4::splat_f32(0.5));
    crate::math::trunc_i32_bounded_v128(scaled.0)
}

/// One RGBA pixel from four channels; `pack_u8` on the host, one bounded trunc on wasm.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_u8x4(c: [f32; 4]) -> [u8; 4] {
    let i32s = pack_u8_lanes(Lane4::from_f32s(c[0], c[1], c[2], c[3]));
    #[cfg(target_feature = "relaxed-simd")]
    {
        let bytes = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12>(i32s, i32s);
        (i32x4_extract_lane::<0>(bytes) as u32).to_le_bytes()
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        let i16s = i16x8_narrow_i32x4(i32s, i32s);
        let u8s = u8x16_narrow_i16x8(i16s, i16s);
        (i32x4_extract_lane::<0>(u8s) as u32).to_le_bytes()
    }
}

/// One RGBA pixel from four channels; `pack_u8` on the host, one bounded trunc on wasm.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn pack_u8x4(c: [f32; 4]) -> [u8; 4] {
    [pack_u8(c[0]), pack_u8(c[1]), pack_u8(c[2]), pack_u8(c[3])]
}

/// Scalar-channel variant of `pack_u8x4`, with no array argument at the call site.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_u8x4_scalar(r: f32, g: f32, b: f32, a: f32) -> [u8; 4] {
    let i32s = pack_u8_lanes(Lane4::from_f32s(r, g, b, a));
    #[cfg(target_feature = "relaxed-simd")]
    {
        let bytes = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12>(i32s, i32s);
        (i32x4_extract_lane::<0>(bytes) as u32).to_le_bytes()
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        let i16s = i16x8_narrow_i32x4(i32s, i32s);
        let u8s = u8x16_narrow_i16x8(i16s, i16s);
        (i32x4_extract_lane::<0>(u8s) as u32).to_le_bytes()
    }
}

/// Scalar-channel variant of `pack_u8x4`, with no array argument at the call site.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn pack_u8x4_scalar(r: f32, g: f32, b: f32, a: f32) -> [u8; 4] {
    [pack_u8(r), pack_u8(g), pack_u8(b), pack_u8(a)]
}

/// Four SOA channel quads as interleaved RGBA8 pixels `[TL, TR, BL, BR]`, bit-identical to
/// `Lane4::pack_rgba8_quad` but on the bounded trunc: four one-op conversions per quad on
/// `+relaxed-simd`, where the saturating form costs six ops per channel.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_rgba8_quad(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    #[cfg(target_feature = "relaxed-simd")]
    let px = v128_or(
        v128_or(pack_u8_lanes(r), i32x4_shl(pack_u8_lanes(g), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes(b), 16),
            i32x4_shl(pack_u8_lanes(a), 24),
        ),
    );
    #[cfg(not(target_feature = "relaxed-simd"))]
    let px = {
        let rg = i16x8_narrow_i32x4(pack_u8_lanes(r), pack_u8_lanes(g));
        let ba = i16x8_narrow_i32x4(pack_u8_lanes(b), pack_u8_lanes(a));
        let planar = u8x16_narrow_i16x8(rg, ba);
        i8x16_shuffle::<0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15>(planar, planar)
    };
    [
        (i32x4_extract_lane::<0>(px) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(px) as u32).to_le_bytes(),
        (i32x4_extract_lane::<2>(px) as u32).to_le_bytes(),
        (i32x4_extract_lane::<3>(px) as u32).to_le_bytes(),
    ]
}

/// Four SOA channel quads as packed RGBA8 words with `alpha_or` forced into each word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_rgba8_quad_or_words(r: Lane4, g: Lane4, b: Lane4, a: Lane4, alpha_or: u32) -> [u32; 4] {
    #[cfg(target_feature = "relaxed-simd")]
    let px = v128_or(
        v128_or(pack_u8_lanes(r), i32x4_shl(pack_u8_lanes(g), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes(b), 16),
            i32x4_shl(pack_u8_lanes(a), 24),
        ),
    );
    #[cfg(not(target_feature = "relaxed-simd"))]
    let px = {
        let rg = i16x8_narrow_i32x4(pack_u8_lanes(r), pack_u8_lanes(g));
        let ba = i16x8_narrow_i32x4(pack_u8_lanes(b), pack_u8_lanes(a));
        let planar = u8x16_narrow_i16x8(rg, ba);
        i8x16_shuffle::<0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15>(planar, planar)
    };
    let px = v128_or(px, i32x4_splat(alpha_or as i32));
    [
        i32x4_extract_lane::<0>(px) as u32,
        i32x4_extract_lane::<1>(px) as u32,
        i32x4_extract_lane::<2>(px) as u32,
        i32x4_extract_lane::<3>(px) as u32,
    ]
}

/// Four SOA channel quads as packed RGBA8 words with `alpha_or` forced into each word.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn pack_rgba8_quad_or_words(r: Lane4, g: Lane4, b: Lane4, a: Lane4, alpha_or: u32) -> [u32; 4] {
    let [p0, p1, p2, p3] = pack_rgba8_quad(r, g, b, a);
    [
        u32::from_le_bytes(or_packed_px(p0, alpha_or)),
        u32::from_le_bytes(or_packed_px(p1, alpha_or)),
        u32::from_le_bytes(or_packed_px(p2, alpha_or)),
        u32::from_le_bytes(or_packed_px(p3, alpha_or)),
    ]
}

/// Four SOA channel quads as interleaved RGBA8 pixels with `alpha_or` forced into each word.
#[inline(always)]
fn pack_rgba8_quad_or(r: Lane4, g: Lane4, b: Lane4, a: Lane4, alpha_or: u32) -> [[u8; 4]; 4] {
    let w = pack_rgba8_quad_or_words(r, g, b, a, alpha_or);
    [
        w[0].to_le_bytes(),
        w[1].to_le_bytes(),
        w[2].to_le_bytes(),
        w[3].to_le_bytes(),
    ]
}

/// Four SOA channel quads as interleaved RGBA8 pixels; `pack_u8` on the host.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn pack_u8_lane4(v: Lane4) -> [u8; 4] {
    let a = v.to_f32s();
    [pack_u8(a[0]), pack_u8(a[1]), pack_u8(a[2]), pack_u8(a[3])]
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(never)]
fn pack_rgba8_quad(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    let (r, g, b, a) = (
        pack_u8_lane4(r),
        pack_u8_lane4(g),
        pack_u8_lane4(b),
        pack_u8_lane4(a),
    );
    [
        [r[0], g[0], b[0], a[0]],
        [r[1], g[1], b[1], a[1]],
        [r[2], g[2], b[2], a[2]],
        [r[3], g[3], b[3], a[3]],
    ]
}

/// Opaque alpha for an `alpha: false` buffer; the other channels pass through unchanged.
#[inline(always)]
fn force_alpha(rgba: [f32; 4], force: bool) -> [f32; 4] {
    if force {
        [rgba[0], rgba[1], rgba[2], 1.0]
    } else {
        rgba
    }
}

/// Packed `px | 0xFF00_0000`: the RGBA8 alpha byte becomes 255.
#[inline(always)]
fn force_alpha_packed(px: [u8; 4], force: bool) -> [u8; 4] {
    if force {
        [px[0], px[1], px[2], 255]
    } else {
        px
    }
}

/// An `alpha: false` buffer has no alpha channel, so `COLOR_WRITEMASK` cannot suppress it.
#[inline(always)]
fn force_alpha_mask(mask: [bool; 4], force: bool) -> [bool; 4] {
    if force {
        [mask[0], mask[1], mask[2], true]
    } else {
        mask
    }
}

/// ORs `alpha_or` (`0` or `0xFF00_0000`) into one packed RGBA8 pixel, so a forced
/// opaque alpha is one branchless OR per pixel rather than a per-quad select.
#[inline(always)]
fn or_packed_px(px: [u8; 4], alpha_or: u32) -> [u8; 4] {
    (u32::from_le_bytes(px) | alpha_or).to_le_bytes()
}

/// Margin, in pixels, added around a box before it is declared centre-free.
/// Edge functions evaluate in f32, so a centre this close to the box may still pass the
/// fill rule; keeping such slivers prepared preserves bit-exact coverage.
const PIXEL_CENTER_GUARD: f64 = 1.0e-3;

/// True when the box `[min_x, max_x] x [min_y, max_y]` contains a pixel centre.
/// Centres are `x + 0.5`, so the covered integer range is
/// `[ceil(min - 0.5), floor(max - 0.5) + 1)`; `f64` keeps the bound math exact.
fn covers_a_pixel_center(min_x: f32, max_x: f32, min_y: f32, max_y: f32) -> bool {
    let x0 = (min_x as f64 - 0.5 - PIXEL_CENTER_GUARD).ceil();
    let x1 = (max_x as f64 - 0.5 + PIXEL_CENTER_GUARD).floor() + 1.0;
    let y0 = (min_y as f64 - 0.5 - PIXEL_CENTER_GUARD).ceil();
    let y1 = (max_y as f64 - 0.5 + PIXEL_CENTER_GUARD).floor() + 1.0;
    x0 < x1 && y0 < y1
}

/// One triangle after near-plane clipping, projection, and culling.
#[derive(Clone, Copy)]
struct PreparedTri {
    /// Top-down screen positions.
    pos: [[f32; 2]; 3],
    /// Window depth per vertex (already mapped through the depth range).
    z: [f32; 3],
    /// `1 / w_clip` per vertex; `gl_FragCoord.w`.
    inv_w: [f32; 3],
    /// Reciprocal of the signed double area, always positive after normalization.
    inv_area: f32,
    /// Constant per-fragment depth bias from `glPolygonOffset`.
    depth_bias: f32,
    /// Clamped screen AABB: `min` inclusive, `max` exclusive.
    min: [i32; 2],
    max: [i32; 2],
    front_facing: bool,
    /// `1 / inv_w[0]` when all three vertex reciprocals are equal, finite, and positive;
    /// `0.0` otherwise, so VRS centre interpolation skips the affine check per group.
    inv_inv_w: f32,
    /// First of `3 * vary_stride` interleaved `(v0, v1-v0, v2-v0)` values in the arena.
    vary_base: usize,
}

/// `1 / inv_w[0]` when every vertex shares one finite positive reciprocal, else `0.0`.
#[inline(always)]
fn tri_affine_inv_inv_w(iw: [f32; 3]) -> f32 {
    if iw[0] >= f32::MIN_POSITIVE && iw[0].is_finite() && iw[0] == iw[1] && iw[1] == iw[2] {
        1.0 / iw[0]
    } else {
        0.0
    }
}

/// `gl_FragDepth` lanes of one batch quad, read from the `frag_out::DEPTH` output slot.
#[inline(always)]
fn frag_depth_quad(batch: &Batch, ql: usize) -> Lane4 {
    let slot = frag_out::DEPTH as usize;
    batch.outs[slot / 4][slot % 4].0[ql]
}

/// One lane of the `gl_FragDepth` output, read in place so no vector is spilled to index it.
#[inline(always)]
fn frag_depth_lane(batch: &Batch, ql: usize, li: usize) -> f32 {
    let slot = frag_out::DEPTH as usize;
    let row = &batch.outs[slot / 4][slot % 4];
    match li & 3 {
        0 => lane16_of(row, ql * 4),
        1 => lane16_of(row, ql * 4 + 1),
        2 => lane16_of(row, ql * 4 + 2),
        _ => lane16_of(row, ql * 4 + 3),
    }
}

/// One lane of the interpolated batch depth, read with a constant lane per branch.
#[inline(always)]
fn depth_lane(batch: &Batch, ql: usize, li: usize) -> f32 {
    match li & 3 {
        0 => lane_of(batch.depth[ql], 0),
        1 => lane_of(batch.depth[ql], 1),
        2 => lane_of(batch.depth[ql], 2),
        _ => lane_of(batch.depth[ql], 3),
    }
}

/// Resolves `gl_FragDepth` to window depth: NaN keeps the interpolated `z`, then clamps.
#[inline(always)]
fn resolve_frag_depth(written: f32, interpolated: f32) -> f32 {
    if written.is_nan() {
        interpolated
    } else {
        written.clamp(0.0, 1.0)
    }
}

/// One directed edge plane `e(x, y) = a*x + b*y + c` with its fill rule.
#[derive(Clone, Copy)]
struct Edge {
    a: f32,
    b: f32,
    c: f32,
    top_left: bool,
}

impl PreparedTri {
    /// Directed edge `i` as a plane `a*x + b*y + c` with its fill rule.
    #[inline(always)]
    fn edge(&self, i: usize) -> Edge {
        let p = self.pos[i];
        let q = self.pos[(i + 1) % 3];
        Edge {
            a: p[1] - q[1],
            b: q[0] - p[0],
            c: p[0] * q[1] - q[0] * p[1],
            top_left: (p[1] == q[1] && q[0] < p[0]) || (q[1] < p[1]),
        }
    }

    fn edges(&self) -> [Edge; 3] {
        [self.edge(0), self.edge(1), self.edge(2)]
    }
}

/// Acceptance threshold of one edge: top-left edges accept `e == 0`, the rest need `e > 0`.
/// Every positive f32 is at least the smallest subnormal, so `e >= threshold` is exact.
#[inline(always)]
fn edge_threshold(top_left: bool) -> f32 {
    if top_left {
        0.0
    } else {
        f32::from_bits(1)
    }
}

/// Per-edge splat thresholds for the SIMD fill-rule compare.
#[inline(always)]
fn edge_thresholds(edges: &[Edge; 3]) -> [Lane4; 3] {
    [
        Lane4::splat_f32(edge_threshold(edges[0].top_left)),
        Lane4::splat_f32(edge_threshold(edges[1].top_left)),
        Lane4::splat_f32(edge_threshold(edges[2].top_left)),
    ]
}

/// True when every corner of the tile's sample box `[xa, xb] x [ya, yb]` is inside `edge` by
/// a margin that survives f32 rounding. An affine edge is extremal at a box corner, so the
/// four corners decide the box.
#[inline(always)]
fn edge_interior_box(edge: Edge, xa: f32, ya: f32, xb: f32, yb: f32) -> bool {
    let (a, b, c) = (edge.a, edge.b, edge.c);
    let (aa, ab, ac) = (a.abs(), b.abs(), c.abs());
    let eya = ya * b + c;
    let eyb = yb * b + c;
    // `|b| * |y| + |c|` is shared by the two x corners of a row.
    let mya = ab * ya.abs() + ac;
    let myb = ab * yb.abs() + ac;
    let (xa_abs, xb_abs) = (xa.abs(), xb.abs());
    let margin = EDGE_INTERIOR_MARGIN;
    xa * a + eya > (aa * xa_abs + mya) * margin
        && xb * a + eya > (aa * xb_abs + mya) * margin
        && xa * a + eyb > (aa * xa_abs + myb) * margin
        && xb * a + eyb > (aa * xb_abs + myb) * margin
}

/// True when every sample in the pixel box `[x0, x1) x [y0, y1)` passes every fill rule.
/// An affine edge is extremal at a box corner, so the four corner samples decide the box;
/// non-top-left edges need strict positivity because their rule is `>`.
#[inline(never)]
fn box_interior(tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
    let edges = tri.edges();
    let xa = x0 as f32 + 0.5;
    let xb = x1 as f32 - 0.5;
    let ya = y0 as f32 + 0.5;
    let yb = y1 as f32 - 0.5;
    for edge in &edges {
        // Same `x * a + (y * b + c)` order as the per-quad edge evaluation.
        let eya = ya * edge.b + edge.c;
        let eyb = yb * edge.b + edge.c;
        let c0 = xa * edge.a + eya;
        let c1 = xb * edge.a + eya;
        let c2 = xa * edge.a + eyb;
        let c3 = xb * edge.a + eyb;
        let inside = if edge.top_left {
            c0 >= 0.0 && c1 >= 0.0 && c2 >= 0.0 && c3 >= 0.0
        } else {
            c0 > 0.0 && c1 > 0.0 && c2 > 0.0 && c3 > 0.0
        };
        if !inside {
            return false;
        }
    }
    true
}

/// True when one triangle provably covers a full 32x32 tile inside the clip rect.
/// The four corner pixel centers are the extremes of the tile, so linear edge
/// functions stay strictly positive for every interior sample when the corners do.
fn tri_covers_tile(tri: &PreparedTri, tile: Rect, clip: Rect, width: i32, height: i32) -> bool {
    if tile.w != TILE_SIZE || tile.h != TILE_SIZE {
        return false;
    }
    let x1 = tile.x + TILE_SIZE;
    let y1 = tile.y + TILE_SIZE;
    if tile.x < clip.x || tile.y < clip.y || x1 > clip.x + clip.w || y1 > clip.y + clip.h {
        return false;
    }
    if tile.x < 0 || tile.y < 0 || x1 > width || y1 > height {
        return false;
    }
    if tri.min[0] > tile.x || tri.min[1] > tile.y || tri.max[0] < x1 || tri.max[1] < y1 {
        return false;
    }
    let xa = tile.x as f32 + 0.5;
    let xb = x1 as f32 - 0.5;
    let ya = tile.y as f32 + 0.5;
    let yb = y1 as f32 - 0.5;
    edge_interior_box(tri.edge(0), xa, ya, xb, yb)
        && edge_interior_box(tri.edge(1), xa, ya, xb, yb)
        && edge_interior_box(tri.edge(2), xa, ya, xb, yb)
}

/// Immutable per-draw parameters shared by the binning and rasterization passes.
#[derive(Clone, Copy)]
struct DrawCtx<'a> {
    program: &'a CompiledProgram,
    fs_uniforms: &'a [f32],
    samplers: &'a dyn TextureSampler,
    state: &'a DrawState,
    clip: Rect,
    height: f32,
    vary_stride: usize,
    flat_mask: u64,
    uses_discard: bool,
    /// Trivial fragment pattern usable without the VM, when the draw qualifies for path B.
    fast_color: Option<TrivialFragment>,
    /// Pre-packed `ConstantColor` / `UniformColor` payloads for the path B byte write.
    fast_rgba: Option<[f32; 4]>,
    fast_packed: Option<[u8; 4]>,
    /// MRT outputs the fragment shader writes.
    color_outputs: usize,
    writes_color: bool,
    /// Target plane availability, mirrored so the tile cache can skip absent planes.
    has_depth: bool,
    has_stencil: bool,
    /// Planes the tile cache loads and writes back for this draw.
    cache: CachePlan,
    /// `builtin_id::*` bits the fragment stage loads; zero skips builtin packing.
    builtin_mask: u16,
    /// Depth is read or written, so `quad` must interpolate window `z`.
    needs_depth: bool,
    /// Some per-pixel test can fail (depth or a real stencil plane), so quads run `test_px`.
    has_pixel_test: bool,
    /// Opaque single-RGBA8 draw with no depth, stencil, blend, or color mask: a sampled
    /// shader can write packed bytes straight into the tile cache.
    opaque_direct_color: bool,
    /// Target color attachment 0 is an 8-bit normalized plane, so the tile cache can hold it.
    color_is_rgba8: bool,
    /// `alpha: false` drawing buffer: every color write stores alpha 1.0.
    force_opaque_alpha: bool,
    /// True when `draw_lines` may pack line fragments into the 16-lane batch.
    line_batching: bool,
    /// The fragment shader writes `gl_FragDepth`, so window depth comes from the shader.
    frag_depth: bool,
    /// Context quality toggle: pack 16 quad centres into one 16-lane fragment batch.
    vrs_2x2: bool,
}

impl DrawCtx<'_> {
    fn is_flat(&self, slot: usize) -> bool {
        (self.flat_mask >> slot) & 1 != 0
    }

    /// Fast path 1: depth-free solid fill or stencil-only mask with a tile cache.
    fn fast_solid_or_stencil(&self) -> bool {
        if self.needs_depth || self.uses_discard {
            return false;
        }
        let solid = matches!(
            self.fast_color,
            Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
        );
        if !solid && self.writes_color {
            return false;
        }
        !self.writes_color || (!self.state.blend.enabled && self.state.color_mask == [true; 4])
    }

    /// Fast path 2: opaque, depth-tested, single-RGBA8 shader with no stencil or blend.
    fn fast_opaque(&self) -> bool {
        opaque_draw(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.uses_discard,
            self.fast_color,
            self.has_depth,
        )
    }

    /// Fast path 2b: `fast_opaque` for an alpha-cutout shader, whose discard defers the
    /// depth write to the flush but never invalidates the early-Z rejection.
    fn fast_opaque_discard(&self) -> bool {
        opaque_discard_draw(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.uses_discard,
            self.fast_color,
            self.has_depth,
        )
    }

    /// Fast path 3: the depth-test-free sibling of `fast_opaque`.
    fn fast_opaque_untested(&self) -> bool {
        opaque_untested_draw(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.uses_discard,
            self.fast_color,
        )
    }

    /// Fast path 4: the 4-wide alpha-blend formula family, or `None` for the general path.
    fn blend_fast_kind(&self) -> BlendFastKind {
        blend_fast_kind(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.color_is_rgba8,
        )
    }
}

/// Opaque, depth-tested, single-RGBA8 draw: the tile cache can early-Z and pack bytes.
/// `LEQUAL` (the Three.js and MapLibre default) shares the path with `LESS`; read-only
/// `EQUAL`/`GREATER`/`GEQUAL` with `depthMask(false)` (the depth-prepass shade pass and
/// deferred lighting volumes) share it too because depth never changes.
fn opaque_draw(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    uses_discard: bool,
    fast_color: Option<TrivialFragment>,
    has_depth: bool,
) -> bool {
    writes_color
        && color_outputs == 1
        && has_depth
        && !uses_discard
        && fast_color.is_none()
        && !state.stencil.enabled
        && state.depth.test_enabled
        && (matches!(state.depth.func, CompareFunc::Less | CompareFunc::Lequal)
            || (!state.depth.write_mask
                && matches!(
                    state.depth.func,
                    CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
                )))
        && !state.blend.enabled
        && state.color_mask == [true; 4]
}

/// Opaque, depth-tested, single-RGBA8 cutout draw: `fast_opaque` with discard allowed.
fn opaque_discard_draw(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    uses_discard: bool,
    fast_color: Option<TrivialFragment>,
    has_depth: bool,
) -> bool {
    writes_color
        && color_outputs == 1
        && has_depth
        && uses_discard
        && fast_color.is_none()
        && !state.stencil.enabled
        && state.depth.test_enabled
        && matches!(state.depth.func, CompareFunc::Less | CompareFunc::Lequal)
        && !state.blend.enabled
        && state.color_mask == [true; 4]
}

/// Opaque, untested, single-RGBA8 draw with a non-trivial shader: depth is inert.
fn opaque_untested_draw(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    uses_discard: bool,
    fast_color: Option<TrivialFragment>,
) -> bool {
    writes_color
        && color_outputs == 1
        && !uses_discard
        && fast_color.is_none()
        && !state.stencil.enabled
        && !state.depth.test_enabled
        && !state.blend.enabled
        && state.color_mask == [true; 4]
        && state.draw_buffers[0] == Some(0)
}

/// The alpha factor pair of an additive `SRC_ALPHA` / `ONE` RGB blend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SrcAlphaOneAlpha {
    /// `SRC_ALPHA` / `ONE`: `src.a * src.a + dst.a`.
    SrcAlpha,
    /// `ONE` / `ONE`: `src.a + dst.a`.
    One,
    /// `ZERO` / `ONE`: the destination alpha is kept.
    Keep,
}

/// Which 4-wide alpha-blend formula a draw can use in the cached flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlendFastKind {
    /// Not eligible: keep the per-pixel general path.
    None,
    /// `SRC_ALPHA` / `ONE_MINUS_SRC_ALPHA` RGB, with either alpha factor pair.
    SrcAlpha { alpha_one: bool },
    /// `SRC_ALPHA` / `ONE_MINUS_SRC_ALPHA` RGB (`Add`), alpha `ZERO` / `ONE`: alpha is kept.
    SrcAlphaKeepAlpha,
    /// `SRC_ALPHA` / `ONE_MINUS_SRC_ALPHA` RGB (`Add`), alpha `ONE` / `ONE_MINUS_SRC_ALPHA`
    /// with `ReverseSubtract`: `dst.a - src.a * (1 - src.a)`.
    SrcAlphaAlphaReverse,
    /// `ONE` / `ONE_MINUS_SRC_ALPHA` for both RGB and alpha (premultiplied).
    Premult,
    /// `ONE` / `ONE` for both RGB and alpha (additive): `src + dst`, saturated on pack.
    OneOne,
    /// `SRC_ALPHA` / `ONE` RGB (`Add`) with one exact alpha factor pair: `src * src.a + dst`.
    SrcAlphaOne { alpha: SrcAlphaOneAlpha },
    /// `DST_COLOR` / `ZERO` for both RGB and alpha (multiply): `src * dst`.
    Multiply,
    /// `SUBTRACT` RGB with `ONE` / `ONE`, `ADD` alpha with `ONE` / `ONE`: `src - dst`.
    SubtractOneOne,
    /// `REVERSE_SUBTRACT` RGB with `ONE` / `ONE`, `ADD` alpha with `ONE` / `ONE`: `dst - src`.
    ReverseSubtractOneOne,
    /// `ADD` with `CONSTANT_ALPHA` / `ONE_MINUS_CONSTANT_ALPHA` on every channel.
    ConstantAlpha(u32),
    /// `SRC_COLOR` / `ONE_MINUS_SRC_COLOR` RGB, `ONE` / `ONE_MINUS_SRC_ALPHA` alpha, RGB
    /// `ADD` and alpha `SUBTRACT`: `src * src + dst * (1 - src)` and `a - dst.a * (1 - a)`.
    SrcColorSubtractAlpha,
    /// `CONSTANT_COLOR` / `ONE` RGB and `ONE` / `ONE_MINUS_CONSTANT_ALPHA` alpha, RGB `ADD`
    /// and alpha `REVERSE_SUBTRACT`: `src * c + dst` and `dst.a * (1 - c.a) - a`.
    ConstantColorReverseAlpha([u32; 4]),
    /// `ONE` / `ONE_MINUS_SRC_COLOR` RGB and `ONE` / `ONE_MINUS_SRC_COLOR` alpha (screen):
    /// `src + dst * (1 - src)`.
    Screen,
    /// `MIN` for both equations: component-wise `min`, blend factors ignored.
    Min,
    /// `MAX` for both equations: component-wise `max`, blend factors ignored.
    Max,
}

impl BlendFastKind {
    /// True for the additive canvas blend families whose result can leave `0..=1` (subtract
    /// goes negative), so the cached pack clamps to the scalar `pack_u8` range first.
    #[inline(always)]
    fn needs_unit_clamp(self) -> bool {
        matches!(
            self,
            BlendFastKind::SubtractOneOne
                | BlendFastKind::ReverseSubtractOneOne
                | BlendFastKind::ConstantAlpha(_)
                | BlendFastKind::SrcColorSubtractAlpha
                | BlendFastKind::ConstantColorReverseAlpha(_)
                | BlendFastKind::Screen
        )
    }
}

/// Single-RGBA8, unstencilled blend draw whose factors collapse to one SIMD formula.
fn blend_fast_kind(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    color_is_rgba8: bool,
) -> BlendFastKind {
    let blend = &state.blend;
    let depth_ok = !state.depth.test_enabled
        || matches!(
            state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal | CompareFunc::Always
        )
        || (!state.depth.write_mask
            && matches!(
                state.depth.func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            ));
    if !writes_color
        || color_outputs != 1
        || !color_is_rgba8
        || state.draw_buffers[0] != Some(0)
        || state.stencil.enabled
        || state.color_mask != [true; 4]
        || !blend.enabled
        || !depth_ok
    {
        return BlendFastKind::None;
    }
    let one = |f: BlendFactor| f == BlendFactor::One;
    let all_one =
        one(blend.src_rgb) && one(blend.dst_rgb) && one(blend.src_alpha) && one(blend.dst_alpha);
    // MIN/MAX ignore every blend factor, so only the equations matter.
    if blend.eq_rgb == BlendEquation::Min && blend.eq_alpha == BlendEquation::Min {
        return BlendFastKind::Min;
    }
    if blend.eq_rgb == BlendEquation::Max && blend.eq_alpha == BlendEquation::Max {
        return BlendFastKind::Max;
    }
    // The canvas `subtract` / `reverse-subtract` families: RGB subtract with `ONE`/`ONE`
    // factors and additive alpha.
    if blend.eq_alpha == BlendEquation::Add && all_one {
        if blend.eq_rgb == BlendEquation::Subtract {
            return BlendFastKind::SubtractOneOne;
        }
        if blend.eq_rgb == BlendEquation::ReverseSubtract {
            return BlendFastKind::ReverseSubtractOneOne;
        }
    }
    if blend.eq_rgb == BlendEquation::Add && blend.eq_alpha == BlendEquation::ReverseSubtract {
        if blend.src_rgb == BlendFactor::SrcAlpha
            && blend.dst_rgb == BlendFactor::OneMinusSrcAlpha
            && blend.src_alpha == BlendFactor::One
            && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
        {
            return BlendFastKind::SrcAlphaAlphaReverse;
        }
        // `CONSTANT_COLOR`/`ONE` RGB with `ONE`/`ONE_MINUS_CONSTANT_ALPHA` reverse alpha.
        if blend.src_rgb == BlendFactor::ConstantColor
            && blend.dst_rgb == BlendFactor::One
            && blend.src_alpha == BlendFactor::One
            && blend.dst_alpha == BlendFactor::OneMinusConstantAlpha
        {
            return BlendFastKind::ConstantColorReverseAlpha(
                blend.constant_color.map(f32::to_bits),
            );
        }
        return BlendFastKind::None;
    }
    if blend.eq_rgb == BlendEquation::Add && blend.eq_alpha == BlendEquation::Subtract {
        if blend.src_rgb == BlendFactor::SrcColor
            && blend.dst_rgb == BlendFactor::OneMinusSrcColor
            && blend.src_alpha == BlendFactor::One
            && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
        {
            return BlendFastKind::SrcColorSubtractAlpha;
        }
        return BlendFastKind::None;
    }
    if blend.eq_rgb != BlendEquation::Add || blend.eq_alpha != BlendEquation::Add {
        return BlendFastKind::None;
    }
    if blend.src_rgb == BlendFactor::SrcAlpha && blend.dst_rgb == BlendFactor::OneMinusSrcAlpha {
        if blend.src_alpha == BlendFactor::SrcAlpha
            && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
        {
            return BlendFastKind::SrcAlpha { alpha_one: false };
        }
        if blend.src_alpha == BlendFactor::One && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha {
            return BlendFastKind::SrcAlpha { alpha_one: true };
        }
        if blend.src_alpha == BlendFactor::Zero && blend.dst_alpha == BlendFactor::One {
            return BlendFastKind::SrcAlphaKeepAlpha;
        }
        return BlendFastKind::None;
    }
    if blend.src_rgb == BlendFactor::ConstantAlpha
        && blend.dst_rgb == BlendFactor::OneMinusConstantAlpha
        && blend.src_alpha == BlendFactor::ConstantAlpha
        && blend.dst_alpha == BlendFactor::OneMinusConstantAlpha
    {
        return BlendFastKind::ConstantAlpha(blend.constant_color[3].to_bits());
    }
    if blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::OneMinusSrcColor
        && blend.src_alpha == BlendFactor::One
        && matches!(
            blend.dst_alpha,
            BlendFactor::OneMinusSrcColor | BlendFactor::OneMinusSrcAlpha
        )
    {
        return BlendFastKind::Screen;
    }
    if blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::OneMinusSrcAlpha
        && blend.src_alpha == BlendFactor::One
        && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
    {
        return BlendFastKind::Premult;
    }
    if blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::One
        && blend.src_alpha == BlendFactor::One
        && blend.dst_alpha == BlendFactor::One
    {
        return BlendFastKind::OneOne;
    }
    // Additive alpha blending: `SRC_ALPHA`/`ONE` RGB is what light rays, glowing
    // particles and Three.js `AdditiveBlending` use, and it keeps the 4-wide flush.
    if blend.src_rgb == BlendFactor::SrcAlpha && blend.dst_rgb == BlendFactor::One {
        let alpha = match (blend.src_alpha, blend.dst_alpha) {
            (BlendFactor::SrcAlpha, BlendFactor::One) => SrcAlphaOneAlpha::SrcAlpha,
            (BlendFactor::One, BlendFactor::One) => SrcAlphaOneAlpha::One,
            (BlendFactor::Zero, BlendFactor::One) => SrcAlphaOneAlpha::Keep,
            _ => return BlendFastKind::None,
        };
        return BlendFastKind::SrcAlphaOne { alpha };
    }
    // DstAlpha and DstColor both scale alpha by the destination alpha.
    let alpha_dst = matches!(
        blend.src_alpha,
        BlendFactor::DstColor | BlendFactor::DstAlpha
    );
    if blend.src_rgb == BlendFactor::DstColor
        && blend.dst_rgb == BlendFactor::Zero
        && alpha_dst
        && blend.dst_alpha == BlendFactor::Zero
    {
        return BlendFastKind::Multiply;
    }
    BlendFastKind::None
}

/// One 4-wide `BlendFastKind` expression over source and destination bytes. `dst` holds the
/// destination channels as `0..=1` after `div_255`, matching the scalar `blend_rgba` rounding.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_fast_color(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dr: Lane4,
    dg: Lane4,
    db: Lane4,
    da: Lane4,
) -> (Lane4, Lane4, Lane4, Lane4) {
    let d0 = div_255(dr);
    let d1 = div_255(dg);
    let d2 = div_255(db);
    let d3 = div_255(da);
    let inv = Lane4::splat_f32(1.0).sub(sa);
    // `src * sa + dst * inv` is one fused multiply-add per channel: `src.mul_add`
    // saves the separate multiply the scalar `blend_rgba` keeps.
    let blend = |src: Lane4, d: Lane4| src.mul_add(sa, d.mul(inv));
    match kind {
        BlendFastKind::SrcAlpha { alpha_one } => (
            blend(sr, d0),
            blend(sg, d1),
            blend(sb, d2),
            if alpha_one {
                sa.add(d3.mul(inv))
            } else {
                sa.mul(sa).add(d3.mul(inv))
            },
        ),
        // Alpha `ZERO`/`ONE`: keep the destination alpha, exactly as the scalar
        // `src.a * 0.0 + dst.a * 1.0` does, signed zero included.
        BlendFastKind::SrcAlphaKeepAlpha => (
            blend(sr, d0),
            blend(sg, d1),
            blend(sb, d2),
            sa.mul(Lane4::zero()).add(d3.mul(Lane4::splat_f32(1.0))),
        ),
        // Alpha `ONE`/`ONE_MINUS_SRC_ALPHA` with `ReverseSubtract`: `dst - src`.
        BlendFastKind::SrcAlphaAlphaReverse => (
            blend(sr, d0),
            blend(sg, d1),
            blend(sb, d2),
            d3.mul(inv).sub(sa.mul(Lane4::splat_f32(1.0))),
        ),
        BlendFastKind::Premult => (
            sr.add(d0.mul(inv)),
            sg.add(d1.mul(inv)),
            sb.add(d2.mul(inv)),
            sa.add(d3.mul(inv)),
        ),
        BlendFastKind::OneOne => (sr.add(d0), sg.add(d1), sb.add(d2), sa.add(d3)),
        // `src * src.a + dst`, in the scalar `blend_rgba` order so the bytes match it.
        BlendFastKind::SrcAlphaOne { alpha } => (
            sr.mul(sa).add(d0),
            sg.mul(sa).add(d1),
            sb.mul(sa).add(d2),
            match alpha {
                SrcAlphaOneAlpha::SrcAlpha => sa.mul(sa).add(d3),
                SrcAlphaOneAlpha::One => sa.add(d3),
                SrcAlphaOneAlpha::Keep => sa.mul(Lane4::zero()).add(d3.mul(Lane4::splat_f32(1.0))),
            },
        ),
        // `dst * 0.0` keeps signed zero and NaN bit-identical to `blend_rgba`.
        BlendFastKind::Multiply => (
            sr.mul(d0).add(d0.mul(Lane4::zero())),
            sg.mul(d1).add(d1.mul(Lane4::zero())),
            sb.mul(d2).add(d2.mul(Lane4::zero())),
            sa.mul(d3).add(d3.mul(Lane4::zero())),
        ),
        // The canvas blend families below keep the scalar `blend_rgba` multiply/add order
        // (no fused multiply-add) so every packed byte matches the general path.
        BlendFastKind::SubtractOneOne => (sr.sub(d0), sg.sub(d1), sb.sub(d2), sa.add(d3)),
        BlendFastKind::ReverseSubtractOneOne => (d0.sub(sr), d1.sub(sg), d2.sub(sb), sa.add(d3)),
        BlendFastKind::ConstantAlpha(bits) => {
            let c = f32::from_bits(bits);
            let k = Lane4::splat_f32(c);
            let inv_k = Lane4::splat_f32(1.0 - c);
            (
                sr.mul(k).add(d0.mul(inv_k)),
                sg.mul(k).add(d1.mul(inv_k)),
                sb.mul(k).add(d2.mul(inv_k)),
                sa.mul(k).add(d3.mul(inv_k)),
            )
        }
        BlendFastKind::SrcColorSubtractAlpha => {
            let inv_r = Lane4::splat_f32(1.0).sub(sr);
            let inv_g = Lane4::splat_f32(1.0).sub(sg);
            let inv_b = Lane4::splat_f32(1.0).sub(sb);
            (
                sr.mul(sr).add(d0.mul(inv_r)),
                sg.mul(sg).add(d1.mul(inv_g)),
                sb.mul(sb).add(d2.mul(inv_b)),
                sa.sub(d3.mul(inv)),
            )
        }
        BlendFastKind::ConstantColorReverseAlpha(bits) => {
            let c = bits.map(f32::from_bits);
            let inv_ca = 1.0 - c[3];
            (
                sr.mul(Lane4::splat_f32(c[0])).add(d0),
                sg.mul(Lane4::splat_f32(c[1])).add(d1),
                sb.mul(Lane4::splat_f32(c[2])).add(d2),
                d3.mul(Lane4::splat_f32(inv_ca)).sub(sa),
            )
        }
        BlendFastKind::Screen => {
            let inv_r = Lane4::splat_f32(1.0).sub(sr);
            let inv_g = Lane4::splat_f32(1.0).sub(sg);
            let inv_b = Lane4::splat_f32(1.0).sub(sb);
            (
                sr.add(d0.mul(inv_r)),
                sg.add(d1.mul(inv_g)),
                sb.add(d2.mul(inv_b)),
                sa.add(d3.mul(inv)),
            )
        }
        BlendFastKind::Min => (sr.min(d0), sg.min(d1), sb.min(d2), sa.min(d3)),
        BlendFastKind::Max => (sr.max(d0), sg.max(d1), sb.max(d2), sa.max(d3)),
        BlendFastKind::None => (sr, sg, sb, sa),
    }
}

/// True when a discard draw commits opaque single-output RGBA8 straight into the tile cache.
fn discard_cached_commit(ctx: &DrawCtx<'_>) -> bool {
    !ctx.state.stencil.enabled
        && !ctx.state.blend.enabled
        && ctx.state.color_mask == [true; 4]
        && ctx.color_outputs == 1
        && ctx.state.draw_buffers[0] == Some(0)
}

/// Per-draw scratch for one 16-lane fragment batch, reused across draws.
struct Batch {
    /// Quad origin per batch slot; lane `i` samples `qx + (i & 1)`, `qy + (i >> 1)`.
    qx: [i32; QUADS_PER_BATCH],
    qy: [i32; QUADS_PER_BATCH],
    /// Window depth per quad, so queueing one quad is a single 16-byte store.
    depth: [Lane4; QUADS_PER_BATCH],
    /// `gl_FragCoord.w` per quad, filled only when the shader loads it.
    inv_w: [Lane4; QUADS_PER_BATCH],
    /// `gl_FragCoord.xy` per quad, filled only when the shader loads it.
    frag_x: [Lane4; QUADS_PER_BATCH],
    frag_y: [Lane4; QUADS_PER_BATCH],
    /// `gl_PointCoord.xy` per quad, filled only by a point-sprite draw.
    pc_x: [Lane4; QUADS_PER_BATCH],
    pc_y: [Lane4; QUADS_PER_BATCH],
    cov: u32,
    early_ok: u32,
    front: bool,
    quads: usize,
    /// True when the batch holds quads from more than one triangle, so a same-quad
    /// overlap is possible and `has_quad` must run before queueing another quad.
    multi_tri: bool,
    /// `quad_key` of each queued quad, so an overlap test is one compare per quad.
    quad_keys: [u64; QUADS_PER_BATCH],
    /// 2x2 variable-rate shading: one centre sample per quad. `fs_in`, `depth` and `outs`
    /// are shared, indexed by the flat lane `q`.
    vrs_quads: usize,
    /// Tile-local rows any queued VRS quad writes, accumulated as quads are pushed.
    vrs_rows: u32,
    /// Tile-local rows any queued fine quad writes, accumulated as quads are queued.
    rows: u32,
    /// `[qx, qy]` origin of each queued VRS quad.
    vrs_pos: [u64; VRS_QUADS],
    /// Low byte: covered pixels of each quad (bit `i` is pixel `i` of the 2x2 block).
    /// High byte: pixels that passed the per-pixel early-Z test.
    vrs_mask: [u16; VRS_QUADS],
    /// Per-pixel window depth of each quad, so depth writes stay full resolution.
    vrs_depth: [Lane4; VRS_QUADS],
    /// Coarse-VRS group centre barycentrics scratch for its four sub-quads.
    vrs_c1: [f32; 4],
    vrs_c2: [f32; 4],
    /// Staged quad-centre barycentrics for the current VRS slot, indexed by lane.
    vrs_stage_c1: [f32; 4],
    vrs_stage_c2: [f32; 4],
    /// Flat VRS quad index of the first staged lane and how many lanes are staged.
    vrs_stage_start: usize,
    vrs_stage_len: usize,
    fs_in: Vec<Lane16>,
    /// Fragment outputs: `MAX_MRT_OUTPUTS` color vec4s plus the depth vec4 at index 4.
    outs: [[Lane16; 4]; MAX_OUTS],
    /// Reused tape temporary file: every lane is written before it is read, so a batch
    /// pays no per-batch zero fill and no thread-local access.
    tape_regs: [Lane16; 32],
    /// Builtins for the current draw, filled only when its shader loads any.
    builtins: Box<FragmentBuiltins>,
    /// All-zero builtins reused by shaders that load no builtin, so no stack copy.
    zero_builtins: Box<FragmentBuiltins>,
    /// Clipped line endpoint rows and per-step varying scratch, kept off the shadow stack.
    line_a: [f32; MAX_VERTEX_FLOATS],
    line_b: [f32; MAX_VERTEX_FLOATS],
    line_vary: [f32; MAX_VARYING_SLOTS],
    /// Direct affine strip scratch: per-varying plane terms and per-column weights.
    affine_row: [Lane4; MAX_VARYING_SLOTS],
    affine_base: [f32; MAX_VARYING_SLOTS],
    affine_dx: [f32; MAX_VARYING_SLOTS],
    affine_dy: [f32; MAX_VARYING_SLOTS],
    affine_col_w2: [Lane4; AFFINE_COLS],
    affine_col_pw2: [Lane4; AFFINE_COLS],
    /// Last pixel drawn per line-width offset; masked index keeps the table in bounds.
    line_last: [(i32, i32); 16],
    /// Records `draw_lines`' per-draw batch decision for the quad-neighbour regression test.
    #[cfg(test)]
    last_line_batched: bool,
}

/// All-zero fragment builtins; `Lane16::zero()` is not `const`, so this runs once per batch.
fn zero_builtins() -> FragmentBuiltins {
    FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    }
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            qx: [0; QUADS_PER_BATCH],
            qy: [0; QUADS_PER_BATCH],
            depth: [Lane4::zero(); QUADS_PER_BATCH],
            inv_w: [Lane4::zero(); QUADS_PER_BATCH],
            frag_x: [Lane4::zero(); QUADS_PER_BATCH],
            frag_y: [Lane4::zero(); QUADS_PER_BATCH],
            pc_x: [Lane4::zero(); QUADS_PER_BATCH],
            pc_y: [Lane4::zero(); QUADS_PER_BATCH],
            cov: 0,
            early_ok: 0,
            front: true,
            quads: 0,
            multi_tri: false,
            quad_keys: [0; QUADS_PER_BATCH],
            vrs_quads: 0,
            vrs_rows: 0,
            rows: 0,
            vrs_pos: [0; VRS_QUADS],
            vrs_mask: [0; VRS_QUADS],
            vrs_depth: [Lane4::zero(); VRS_QUADS],
            vrs_c1: [0.0; 4],
            vrs_c2: [0.0; 4],
            vrs_stage_c1: [0.0; 4],
            vrs_stage_c2: [0.0; 4],
            vrs_stage_start: 0,
            vrs_stage_len: 0,
            fs_in: Vec::new(),
            outs: [[Lane16::zero(); 4]; MAX_OUTS],
            tape_regs: [Lane16::zero(); 32],
            builtins: Box::new(zero_builtins()),
            zero_builtins: Box::new(zero_builtins()),
            line_a: [0.0; MAX_VERTEX_FLOATS],
            line_b: [0.0; MAX_VERTEX_FLOATS],
            line_vary: [0.0; MAX_VARYING_SLOTS],
            affine_row: [Lane4::zero(); MAX_VARYING_SLOTS],
            affine_base: [0.0; MAX_VARYING_SLOTS],
            affine_dx: [0.0; MAX_VARYING_SLOTS],
            affine_dy: [0.0; MAX_VARYING_SLOTS],
            affine_col_w2: [Lane4::zero(); AFFINE_COLS],
            affine_col_pw2: [Lane4::zero(); AFFINE_COLS],
            line_last: [(i32::MIN, i32::MIN); 16],
            #[cfg(test)]
            last_line_batched: false,
        }
    }
}

impl Batch {
    fn reset(&mut self, stride: usize) {
        self.quads = 0;
        self.vrs_quads = 0;
        self.vrs_rows = 0;
        self.rows = 0;
        self.vrs_stage_start = 0;
        self.vrs_stage_len = 0;
        self.cov = 0;
        self.early_ok = 0;
        self.front = true;
        self.multi_tri = false;
        // Only `draw_points` fills these; every other draw must see zero `gl_PointCoord`.
        self.pc_x = [Lane4::zero(); QUADS_PER_BATCH];
        self.pc_y = [Lane4::zero(); QUADS_PER_BATCH];
        if self.fs_in.len() != stride {
            self.fs_in.resize(stride, Lane16::zero());
        }
        for slot in &mut self.fs_in {
            *slot = Lane16::zero();
        }
    }

    /// True when a queued quad starts at `(qx, qy)`; forces a flush to keep overdraw order.
    #[inline(always)]
    fn has_quad(&self, qx: i32, qy: i32) -> bool {
        // `quads` never exceeds the array, and `min` proves that to the slice check.
        let queued = self.quads.min(QUADS_PER_BATCH);
        self.quad_keys[..queued].contains(&quad_key(qx, qy))
    }

    /// True when a queued variable-rate quad starts at `(qx, qy)`.
    #[inline(always)]
    fn vrs_has_quad(&self, qx: i32, qy: i32) -> bool {
        let queued = self.vrs_quads.min(VRS_QUADS);
        self.vrs_pos[..queued]
            .iter()
            .any(|&p| unpack_vrs_origin(p) == [qx, qy])
    }
}

/// Packs one VRS quad origin into a single word: `qx` low, `qy` high.
#[inline(always)]
fn pack_vrs_origin(qx: i32, qy: i32) -> u64 {
    u64::from(qx as u32) | (u64::from(qy as u32) << 32)
}

/// Splits a packed VRS quad origin back into `[qx, qy]`.
#[inline(always)]
fn unpack_vrs_origin(p: u64) -> [i32; 2] {
    [p as u32 as i32, (p >> 32) as u32 as i32]
}

/// Packs a quad origin into one exact key: `qx` in the high half, `qy` in the low half.
#[inline(always)]
fn quad_key(qx: i32, qy: i32) -> u64 {
    ((qx as u32 as u64) << 32) | (qy as u32 as u64)
}

/// AoS form of one VRS quad centre's fast blend: `src * mul + dst * factor`, or the
/// source operand for the component-wise `Min`/`Max` mode (`mode` 1/2). The source
/// colour is uniform across the quad, so the coefficients are built once per quad.
#[inline(always)]
fn blend_fast_vrs_coeffs(
    kind: BlendFastKind,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) -> (Lane4, Lane4, Lane4, u8) {
    let inv = 1.0 - a;
    match kind {
        BlendFastKind::SrcAlpha { alpha_one } => {
            let at = if alpha_one { a } else { a * a };
            (
                Lane4::from_f32s(r, g, b, at),
                Lane4::from_f32s(a, a, a, 1.0),
                Lane4::from_f32s(inv, inv, inv, inv),
                0,
            )
        }
        BlendFastKind::SrcAlphaKeepAlpha => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(a, a, a, 0.0),
            Lane4::from_f32s(inv, inv, inv, 1.0),
            0,
        ),
        BlendFastKind::SrcAlphaAlphaReverse => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(a, a, a, -1.0),
            Lane4::from_f32s(inv, inv, inv, inv),
            0,
        ),
        BlendFastKind::Premult => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(inv, inv, inv, inv),
            0,
        ),
        BlendFastKind::OneOne => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::splat_f32(1.0),
            0,
        ),
        BlendFastKind::SrcAlphaOne { alpha } => {
            let at = match alpha {
                SrcAlphaOneAlpha::SrcAlpha => a * a,
                SrcAlphaOneAlpha::One => a,
                SrcAlphaOneAlpha::Keep => a * 0.0,
            };
            (
                Lane4::from_f32s(r * a, g * a, b * a, at),
                Lane4::splat_f32(1.0),
                Lane4::splat_f32(1.0),
                0,
            )
        }
        BlendFastKind::Multiply => (
            Lane4::zero(),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(r, g, b, a),
            0,
        ),
        // Mode `3` keeps the scalar multiply/add order with no fused multiply-add, so these
        // canvas families match `blend_rgba` bit for bit.
        BlendFastKind::SubtractOneOne => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(-1.0, -1.0, -1.0, 1.0),
            3,
        ),
        BlendFastKind::ReverseSubtractOneOne => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(-1.0, -1.0, -1.0, 1.0),
            Lane4::splat_f32(1.0),
            3,
        ),
        BlendFastKind::ConstantAlpha(bits) => {
            let c = f32::from_bits(bits);
            let inv_c = 1.0 - c;
            (
                Lane4::from_f32s(r, g, b, a),
                Lane4::splat_f32(c),
                Lane4::splat_f32(inv_c),
                3,
            )
        }
        BlendFastKind::SrcColorSubtractAlpha => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(r, g, b, 1.0),
            Lane4::from_f32s(1.0 - r, 1.0 - g, 1.0 - b, a - 1.0),
            3,
        ),
        BlendFastKind::ConstantColorReverseAlpha(bits) => {
            let c = bits.map(f32::from_bits);
            (
                Lane4::from_f32s(r, g, b, a),
                Lane4::from_f32s(c[0], c[1], c[2], -1.0),
                Lane4::from_f32s(1.0, 1.0, 1.0, 1.0 - c[3]),
                3,
            )
        }
        BlendFastKind::Screen => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(1.0 - r, 1.0 - g, 1.0 - b, inv),
            3,
        ),
        BlendFastKind::Min => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::zero(),
            Lane4::zero(),
            1,
        ),
        BlendFastKind::Max => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::zero(),
            Lane4::zero(),
            2,
        ),
        BlendFastKind::None => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::zero(),
            Lane4::zero(),
            0,
        ),
    }
}

/// Component-wise min or max of two packed RGBA8 pixels.
#[inline(always)]
fn blend_minmax_px(dst: [u8; 4], src: [u8; 4], max: bool) -> [u8; 4] {
    let mut out = [0u8; 4];
    for c in 0..4 {
        out[c] = if max {
            dst[c].max(src[c])
        } else {
            dst[c].min(src[c])
        };
    }
    out
}

/// True when every lane of four source channel quads lies in `0..=1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn src_lanes_in_unit(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> bool {
    let m = u32x4_max(u32x4_max(sr.0, sg.0), u32x4_max(sb.0, sa.0));
    Lane4(u32x4_le(m, i32x4_splat(0x3f80_0000))).mask_all()
}

/// True when every lane of four source channel quads lies in `0..=1`.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn src_lanes_in_unit(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> bool {
    let rs = sr.to_f32s();
    let gs = sg.to_f32s();
    let bs = sb.to_f32s();
    let as_ = sa.to_f32s();
    (0..4).all(|i| {
        [rs[i], gs[i], bs[i], as_[i]]
            .iter()
            .all(|&v| v >= 0.0 && v <= 1.0)
    })
}

/// Fixed-point blend families the `u16x8` helper reproduces.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlendFixedKind {
    SrcAlpha { alpha_one: bool },
    Premult,
    SrcAlphaOne { alpha: SrcAlphaOneAlpha },
}

/// Maps a fast blend kind to its fixed-point family, or `None` for the other formulas.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn blend_fixed_kind(kind: BlendFastKind) -> Option<BlendFixedKind> {
    match kind {
        BlendFastKind::SrcAlpha { alpha_one } => Some(BlendFixedKind::SrcAlpha { alpha_one }),
        BlendFastKind::Premult => Some(BlendFixedKind::Premult),
        BlendFastKind::SrcAlphaOne { alpha } => Some(BlendFixedKind::SrcAlphaOne { alpha }),
        _ => None,
    }
}

/// Exact `round(x / 255)` for `0..=65025` in fixed point, matching the SIMD pair helper.
#[cfg(test)]
#[inline(always)]
fn fp_div255_scalar(x: u32) -> u32 {
    let r = x + 128;
    (r + (r >> 8)) >> 8
}

/// Scalar mirror of the `u16x8` fixed-point blend; used by the parity test on every target.
#[cfg(test)]
fn blend_fixed_pixel(kind: BlendFixedKind, src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let a = u32::from(src[3]);
    let inv = 255 - a;
    let mut out = [0u8; 4];
    match kind {
        BlendFixedKind::SrcAlpha { alpha_one } => {
            for (c, slot) in out.iter_mut().enumerate() {
                let x = u32::from(src[c]) * a + u32::from(dst[c]) * inv;
                *slot = fp_div255_scalar(x) as u8;
            }
            if alpha_one {
                out[3] = fp_div255_scalar(255 * a + u32::from(dst[3]) * inv) as u8;
            }
        }
        BlendFixedKind::Premult => {
            for (c, slot) in out.iter_mut().enumerate() {
                let v = u32::from(src[c]) + fp_div255_scalar(u32::from(dst[c]) * inv);
                *slot = v.min(255) as u8;
            }
        }
        BlendFixedKind::SrcAlphaOne { alpha } => {
            for c in 0..3 {
                let v = fp_div255_scalar(u32::from(src[c]) * a) + u32::from(dst[c]);
                out[c] = v.min(255) as u8;
            }
            let sa = match alpha {
                SrcAlphaOneAlpha::SrcAlpha => a,
                SrcAlphaOneAlpha::One => 255,
                SrcAlphaOneAlpha::Keep => 0,
            };
            let v = fp_div255_scalar(sa * a) + u32::from(dst[3]);
            out[3] = v.min(255) as u8;
        }
    }
    out
}

/// `u16x8` fixed-point `round(x / 255)` for `0..=65025` per lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fp_div255_v128(x: v128) -> v128 {
    let r = i16x8_add(x, i16x8_splat(128));
    let hi = u16x8_shr(r, 8);
    u16x8_shr(i16x8_add(r, hi), 8)
}

/// Replaces the alpha lanes (3 and 7) of a two-pixel `u16x8` source with a constant.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fixed_alpha_lanes(src: v128, alpha: u16) -> v128 {
    let fill = i16x8_splat(alpha as i16);
    i16x8_shuffle::<0, 1, 2, 8, 4, 5, 6, 8>(src, fill)
}

/// Fixed-point blend family codes used by the const-generic pair helpers.
const FIXED_SRC_ALPHA: u8 = 0;
const FIXED_SRC_ALPHA_ONE_ALPHA: u8 = 1;
const FIXED_PREMULT: u8 = 2;
const FIXED_SRC_ALPHA_ONE: u8 = 3;
const FIXED_SRC_ALPHA_ONE_ALPHA_ONE: u8 = 4;
const FIXED_SRC_ALPHA_ONE_KEEP: u8 = 5;

/// Maps a fast blend kind to its fixed-point family code, or `None` for the other formulas.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_fixed_code(kind: BlendFastKind) -> Option<u8> {
    match kind {
        BlendFastKind::SrcAlpha { alpha_one: false } => Some(FIXED_SRC_ALPHA),
        BlendFastKind::SrcAlpha { alpha_one: true } => Some(FIXED_SRC_ALPHA_ONE_ALPHA),
        BlendFastKind::Premult => Some(FIXED_PREMULT),
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        } => Some(FIXED_SRC_ALPHA_ONE),
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        } => Some(FIXED_SRC_ALPHA_ONE_ALPHA_ONE),
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        } => Some(FIXED_SRC_ALPHA_ONE_KEEP),
        _ => None,
    }
}

/// Blends two RGBA8 pixels at once in one `u16x8` vector, specialized on the family code.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_fixed_pair_u16_const<const KIND: u8>(src: v128, dst: v128) -> v128 {
    let a = i16x8_shuffle::<3, 3, 3, 3, 7, 7, 7, 7>(src, src);
    if KIND <= FIXED_SRC_ALPHA_ONE_ALPHA {
        let inv = i16x8_sub(i16x8_splat(255), a);
        let s = if KIND == FIXED_SRC_ALPHA_ONE_ALPHA {
            fixed_alpha_lanes(src, 255)
        } else {
            src
        };
        fp_div255_v128(i16x8_add(i16x8_mul(s, a), i16x8_mul(dst, inv)))
    } else if KIND == FIXED_PREMULT {
        let inv = i16x8_sub(i16x8_splat(255), a);
        let d = fp_div255_v128(i16x8_mul(dst, inv));
        u16x8_min(i16x8_add(src, d), i16x8_splat(255))
    } else {
        let s = if KIND == FIXED_SRC_ALPHA_ONE_ALPHA_ONE {
            fixed_alpha_lanes(src, 255)
        } else if KIND == FIXED_SRC_ALPHA_ONE_KEEP {
            fixed_alpha_lanes(src, 0)
        } else {
            src
        };
        let term = fp_div255_v128(i16x8_mul(s, a));
        u16x8_min(i16x8_add(term, dst), i16x8_splat(255))
    }
}

/// Blends two RGBA8 pixels at once in one `u16x8` vector for the fixed-point families.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_fixed_pair_u16(kind: BlendFixedKind, src: v128, dst: v128) -> v128 {
    match kind {
        BlendFixedKind::SrcAlpha { alpha_one: false } => {
            blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA>(src, dst)
        }
        BlendFixedKind::SrcAlpha { alpha_one: true } => {
            blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE_ALPHA>(src, dst)
        }
        BlendFixedKind::Premult => blend_fixed_pair_u16_const::<FIXED_PREMULT>(src, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        } => blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE>(src, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        } => blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(src, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        } => blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE_KEEP>(src, dst),
    }
}

/// Loads two RGBA8 pixels as eight `u16` lanes, two pixels per vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fixed_dst_pair(p0: [u8; 4], p1: [u8; 4]) -> v128 {
    let word = (u32::from_le_bytes(p0) as u64) | ((u32::from_le_bytes(p1) as u64) << 32);
    u16x8_extend_low_u8x16(u64x2(word, 0))
}

/// Loads two adjacent RGBA8 pixels with one 64-bit load when they do not wrap.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fixed_dst_pair_at(cache: &TileCache, at: usize) -> Option<v128> {
    let row = cache.color.get(at..at + 2)?;
    let word = (u32::from_le_bytes(row[0]) as u64) | ((u32::from_le_bytes(row[1]) as u64) << 32);
    Some(u16x8_extend_low_u8x16(u64x2(word, 0)))
}

/// True when every lane of a single RGBA pixel lies in `0..=1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn channels_in_unit(v: Lane4) -> bool {
    // Adding zero canonicalizes -0.0 so the bit compare matches the scalar range check.
    let v = v.add(Lane4::zero());
    Lane4(u32x4_le(v.0, i32x4_splat(0x3f80_0000))).mask_all()
}

/// Narrows two blended RGBA8 pixels from their `u16x8` result.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn narrow_fixed_pair(v: v128) -> ([u8; 4], [u8; 4]) {
    let bytes = u8x16_narrow_i16x8(v, v);
    (
        (i32x4_extract_lane::<0>(bytes) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(bytes) as u32).to_le_bytes(),
    )
}

/// Packs a channel quad already proved finite and inside `0..=1` into bytes with the same
/// round-to-nearest as `pack_u8`; skips the NaN clamp and range bounds the unit check proved.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_u8_lanes_unit(v: Lane4) -> v128 {
    let scaled = v.mul(Lane4::splat_f32(255.0)).add(Lane4::splat_f32(0.5));
    crate::math::trunc_i32_bounded_v128(scaled.0)
}

/// Packs four finite channel quads (each lane in `0..=2`) into RGBA8 pixels.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_rgba8_quad_finite(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    let clamp_lane = |v: Lane4| -> v128 {
        let scaled = v.mul(Lane4::splat_f32(255.0)).add(Lane4::splat_f32(0.5));
        let i = trunc_i32_bounded_v128(scaled.0);
        i32x4_min(i, i32x4_splat(255))
    };
    let ri = clamp_lane(r);
    let gi = clamp_lane(g);
    let bi = clamp_lane(b);
    let ai = clamp_lane(a);
    let rgba = v128_or(
        v128_or(ri, i32x4_shl(gi, 8)),
        v128_or(i32x4_shl(bi, 16), i32x4_shl(ai, 24)),
    );
    [
        (i32x4_extract_lane::<0>(rgba) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(rgba) as u32).to_le_bytes(),
        (i32x4_extract_lane::<2>(rgba) as u32).to_le_bytes(),
        (i32x4_extract_lane::<3>(rgba) as u32).to_le_bytes(),
    ]
}

/// Packs four finite channel quads (each lane in `0..=2`) into RGBA8 pixels.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn pack_rgba8_quad_finite(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    pack_rgba8_quad(r, g, b, a)
}

/// Min/max blend of four pixels against four packed source pixels.
#[inline(never)]
fn minmax_cached_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let s = pack_rgba8_quad_finite(sr, sg, sb, sa);
    let max = kind == BlendFastKind::Max;
    core::array::from_fn(|i| blend_minmax_px(dst[i], s[i], max))
}

/// Fixed-point cached blend of a four-pixel quad, two pixels per `u16x8` vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_cached_fixed_quad_const<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let packed = v128_or(
        v128_or(pack_u8_lanes_unit(sr), i32x4_shl(pack_u8_lanes_unit(sg), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes_unit(sb), 16),
            i32x4_shl(pack_u8_lanes_unit(sa), 24),
        ),
    );
    let out01 = blend_fixed_pair_u16_const::<KIND>(
        u16x8_extend_low_u8x16(packed),
        fixed_dst_pair(dst[0], dst[1]),
    );
    let out23 = blend_fixed_pair_u16_const::<KIND>(
        u16x8_extend_high_u8x16(packed),
        fixed_dst_pair(dst[2], dst[3]),
    );
    let (p0, p1) = narrow_fixed_pair(out01);
    let (p2, p3) = narrow_fixed_pair(out23);
    [p0, p1, p2, p3]
}

/// Fixed-point cached blend of a four-pixel quad, two pixels per `u16x8` vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_cached_fixed_quad_kind(
    fixed: BlendFixedKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    match fixed {
        BlendFixedKind::SrcAlpha { alpha_one: false } => {
            blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA>(sr, sg, sb, sa, dst)
        }
        BlendFixedKind::SrcAlpha { alpha_one: true } => {
            blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE_ALPHA>(sr, sg, sb, sa, dst)
        }
        BlendFixedKind::Premult => {
            blend_cached_fixed_quad_const::<FIXED_PREMULT>(sr, sg, sb, sa, dst)
        }
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        } => blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE>(sr, sg, sb, sa, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        } => blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(sr, sg, sb, sa, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        } => blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE_KEEP>(sr, sg, sb, sa, dst),
    }
}

/// Fixed-point cached blend of a four-pixel quad, two pixels per `u16x8` vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn blend_cached_fixed_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> Option<[[u8; 4]; 4]> {
    let fixed = blend_fixed_kind(kind)?;
    Some(blend_cached_fixed_quad_kind(fixed, sr, sg, sb, sa, dst))
}

/// Clamps additive canvas blend outputs into the scalar `pack_u8` range before packing.
#[inline(always)]
fn clamp_blend_channels(
    kind: BlendFastKind,
    r: Lane4,
    g: Lane4,
    b: Lane4,
    a: Lane4,
) -> (Lane4, Lane4, Lane4, Lane4) {
    if kind.needs_unit_clamp() {
        let zero = Lane4::zero();
        let one = Lane4::splat_f32(1.0);
        (
            r.max(zero).min(one),
            g.max(zero).min(one),
            b.max(zero).min(one),
            a.max(zero).min(one),
        )
    } else {
        (r, g, b, a)
    }
}

/// Float fast blend for a cached quad, outlined on wasm so the fixed-point path stays small.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn blend_cached_float_fast_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let [dr, dg, db, da] = Lane4::transpose4([
        Lane4::from_u8x4(dst[0]),
        Lane4::from_u8x4(dst[1]),
        Lane4::from_u8x4(dst[2]),
        Lane4::from_u8x4(dst[3]),
    ]);
    let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
    let (or_, og, ob, oa) = clamp_blend_channels(kind, or_, og, ob, oa);
    pack_rgba8_quad_finite(or_, og, ob, oa)
}

/// Exact cached blend for a quad whose source channels all lie in `0..=1`.
#[inline(always)]
fn blend_cached_fast_quad(
    kind: BlendFastKind,
    fixed: bool,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> Option<[[u8; 4]; 4]> {
    if matches!(
        kind,
        BlendFastKind::None | BlendFastKind::SrcAlphaAlphaReverse
    ) || !src_lanes_in_unit(sr, sg, sb, sa)
    {
        return None;
    }
    if matches!(kind, BlendFastKind::Min | BlendFastKind::Max) {
        return Some(minmax_cached_quad(kind, sr, sg, sb, sa, dst));
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if fixed {
            if let Some(px) = blend_cached_fixed_quad(kind, sr, sg, sb, sa, dst) {
                return Some(px);
            }
        }
        return Some(blend_cached_float_fast_quad(kind, sr, sg, sb, sa, dst));
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = fixed;
        let [dr, dg, db, da] = Lane4::transpose4([
            Lane4::from_u8x4(dst[0]),
            Lane4::from_u8x4(dst[1]),
            Lane4::from_u8x4(dst[2]),
            Lane4::from_u8x4(dst[3]),
        ]);
        let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
        let (or_, og, ob, oa) = clamp_blend_channels(kind, or_, og, ob, oa);
        Some(pack_rgba8_quad_finite(or_, og, ob, oa))
    }
}

/// Non-fixed cached blend path, outlined so the fixed-point flush loop stays small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_generic_quad(
    kind: BlendFastKind,
    fixed: bool,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    match blend_cached_fast_quad(kind, fixed, sr, sg, sb, sa, dst) {
        Some(px) => px,
        None => blend_cached_float_quad(kind, sr, sg, sb, sa, dst),
    }
}

/// Float fallback for cached blend quads whose source is outside the in-range fast set.
#[cold]
#[inline(never)]
fn blend_cached_float_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let [dr, dg, db, da] = Lane4::transpose4([
        Lane4::from_u8x4(dst[0]),
        Lane4::from_u8x4(dst[1]),
        Lane4::from_u8x4(dst[2]),
        Lane4::from_u8x4(dst[3]),
    ]);
    let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
    pack_rgba8_quad(or_, og, ob, oa)
}

/// Commits an opaque VRS batch into the tile cache; returns whether Hi-Z was tainted.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_opaque(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let mut tainted = false;
    let mut packed = [[0u8; 4]; 4];
    for q in 0..n {
        let slot = (q >> 2) & QUAD_MASK;
        let lane = q & 3;
        if lane == 0 {
            packed = pack_rgba8_quad_or(
                batch.outs[0][0].0[slot],
                batch.outs[0][1].0[slot],
                batch.outs[0][2].0[slot],
                batch.outs[0][3].0[slot],
                alpha_or,
            );
        }
        let m = vrs_mask_ok(batch.vrs_mask[q]);
        if m == 0 {
            continue;
        }
        let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
        let at0 = ((py0 - tile_y) as usize * TILE_STRIDE + (px0 - tile_x) as usize) & TILE_MASK;
        let at1 = (at0 + 1) & TILE_MASK;
        let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
        let at3 = (at2 + 1) & TILE_MASK;
        if write_depth {
            let (zl, non_finite) = sanitize_depth_lane_masked(batch.vrs_depth[q]);
            let zs = zl.to_f32s();
            let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
            if m == 0xF {
                cache.depth[at0] = z0;
                cache.depth[at1] = z1;
                cache.depth[at2] = z2;
                cache.depth[at3] = z3;
            } else {
                if m & 1 != 0 {
                    cache.depth[at0] = z0;
                }
                if m & 2 != 0 {
                    cache.depth[at1] = z1;
                }
                if m & 4 != 0 {
                    cache.depth[at2] = z2;
                }
                if m & 8 != 0 {
                    cache.depth[at3] = z3;
                }
            }
            if track {
                tainted |= note_block_quad(
                    hiz_written,
                    hiz_written_z,
                    px0,
                    py0,
                    tile_x,
                    tile_y,
                    z0,
                    z1,
                    z2,
                    z3,
                    non_finite,
                    m,
                );
            }
        }
        let px = packed[lane];
        if m == 0xF {
            cache.color[at0] = px;
            cache.color[at1] = px;
            cache.color[at2] = px;
            cache.color[at3] = px;
        } else {
            if m & 1 != 0 {
                cache.color[at0] = px;
            }
            if m & 2 != 0 {
                cache.color[at1] = px;
            }
            if m & 4 != 0 {
                cache.color[at2] = px;
            }
            if m & 8 != 0 {
                cache.color[at3] = px;
            }
        }
    }
    tainted
}

/// Commits a fast-blend VRS batch into the tile cache; returns whether Hi-Z was tainted.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_blend(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let mut tainted = false;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let fixed_kind = blend_fixed_kind(kind);
    for q in 0..n {
        let slot = (q >> 2) & QUAD_MASK;
        let lane = q & 3;
        let m = vrs_mask_ok(batch.vrs_mask[q]);
        if m == 0 {
            continue;
        }
        let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
        let at0 = ((py0 - tile_y) as usize * TILE_STRIDE + (px0 - tile_x) as usize) & TILE_MASK;
        let at1 = (at0 + 1) & TILE_MASK;
        let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
        let at3 = (at2 + 1) & TILE_MASK;
        if write_depth {
            let (zl, non_finite) = sanitize_depth_lane_masked(batch.vrs_depth[q]);
            let zs = zl.to_f32s();
            let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
            if m == 0xF {
                cache.depth[at0] = z0;
                cache.depth[at1] = z1;
                cache.depth[at2] = z2;
                cache.depth[at3] = z3;
            } else {
                if m & 1 != 0 {
                    cache.depth[at0] = z0;
                }
                if m & 2 != 0 {
                    cache.depth[at1] = z1;
                }
                if m & 4 != 0 {
                    cache.depth[at2] = z2;
                }
                if m & 8 != 0 {
                    cache.depth[at3] = z3;
                }
            }
            if track {
                tainted |= note_block_quad(
                    hiz_written,
                    hiz_written_z,
                    px0,
                    py0,
                    tile_x,
                    tile_y,
                    z0,
                    z1,
                    z2,
                    z3,
                    non_finite,
                    m,
                );
            }
        }
        let r = lane_of(batch.outs[0][0].0[slot], lane);
        let g = lane_of(batch.outs[0][1].0[slot], lane);
        let b = lane_of(batch.outs[0][2].0[slot], lane);
        let a = lane_of(batch.outs[0][3].0[slot], lane);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if let Some(fixed) = fixed_kind {
            let src = Lane4::from_f32s(r, g, b, a);
            if channels_in_unit(src) {
                blend_fast_vrs_quad_fixed(cache, fixed, at0, at1, at2, at3, alpha_or, src, m);
                continue;
            }
        }
        blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, m);
    }
    tainted
}

/// Fixed-point VRS quad commit: the quad's uniform source blends four destination
/// pixels as two `u16x8` pairs.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_fast_vrs_quad_fixed(
    cache: &mut TileCache,
    fixed: BlendFixedKind,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    src_lane: Lane4,
    qm: u32,
) {
    let packed = pack_u8_lanes_unit(src_lane);
    let src_bytes =
        i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 0, 0, 0, 0, 0, 0, 0>(packed, packed);
    let src = u16x8_extend_low_u8x16(src_bytes);
    let dst01 = fixed_dst_pair_at(cache, at0)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at0], cache.color[at1]));
    let dst23 = fixed_dst_pair_at(cache, at2)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at2], cache.color[at3]));
    let out01 = blend_fixed_pair_u16(fixed, src, dst01);
    let out23 = blend_fixed_pair_u16(fixed, src, dst23);
    let (p0, p1) = narrow_fixed_pair(out01);
    let (p2, p3) = narrow_fixed_pair(out23);
    let p0 = (u32::from_le_bytes(p0) | alpha_or).to_le_bytes();
    let p1 = (u32::from_le_bytes(p1) | alpha_or).to_le_bytes();
    let p2 = (u32::from_le_bytes(p2) | alpha_or).to_le_bytes();
    let p3 = (u32::from_le_bytes(p3) | alpha_or).to_le_bytes();
    if qm == 0xF {
        cache.color[at0] = p0;
        cache.color[at1] = p1;
        cache.color[at2] = p2;
        cache.color[at3] = p3;
        return;
    }
    if qm & 1 != 0 {
        cache.color[at0] = p0;
    }
    if qm & 2 != 0 {
        cache.color[at1] = p1;
    }
    if qm & 4 != 0 {
        cache.color[at2] = p2;
    }
    if qm & 8 != 0 {
        cache.color[at3] = p3;
    }
}

/// Float fallback for one VRS quad centre, outlined so the dispatcher stays small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_fast_vrs_quad_float(
    cache: &mut TileCache,
    kind: BlendFastKind,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    qm: u32,
) {
    let (src, mul, factor, mode) = blend_fast_vrs_coeffs(kind, r, g, b, a);
    let blend = |dst: [u8; 4]| -> [u8; 4] {
        let d = div_255(Lane4::from_u8x4(dst));
        let out = match mode {
            1 => src.min(d),
            2 => src.max(d),
            3 => src.mul(mul).add(d.mul(factor)),
            _ => src.mul_add(mul, d.mul(factor)),
        };
        or_packed_px(out.to_u8x4(), alpha_or)
    };
    if qm == 0xF {
        let p0 = blend(cache.color[at0]);
        let p1 = blend(cache.color[at1]);
        let p2 = blend(cache.color[at2]);
        let p3 = blend(cache.color[at3]);
        cache.color[at0] = p0;
        cache.color[at1] = p1;
        cache.color[at2] = p2;
        cache.color[at3] = p3;
        return;
    }
    if qm & 1 != 0 {
        cache.color[at0] = blend(cache.color[at0]);
    }
    if qm & 2 != 0 {
        cache.color[at1] = blend(cache.color[at1]);
    }
    if qm & 4 != 0 {
        cache.color[at2] = blend(cache.color[at2]);
    }
    if qm & 8 != 0 {
        cache.color[at3] = blend(cache.color[at3]);
    }
}

/// Fast-blend commit of one VRS quad centre, outlined so the flush loop keeps no vectors.
#[cfg(test)]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_fast_vrs_quad(
    cache: &mut TileCache,
    kind: BlendFastKind,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    qm: u32,
) {
    let at0 = at0 & TILE_MASK;
    let at1 = at1 & TILE_MASK;
    let at2 = at2 & TILE_MASK;
    let at3 = at3 & TILE_MASK;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(fixed) = blend_fixed_kind(kind) {
        let src = Lane4::from_f32s(r, g, b, a);
        if channels_in_unit(src) {
            blend_fast_vrs_quad_fixed(cache, fixed, at0, at1, at2, at3, alpha_or, src, qm);
            return;
        }
    }
    blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, qm);
}

/// Reusable scratch for cold polygon clipping and triangle fanning.
struct ClipScratch {
    poly: ClipPoly,
    scratch: ClipPoly,
    proj: [[f32; 4]; MAX_CLIP_VERTS],
    va: [f32; MAX_VARYING_SLOTS],
    vb: [f32; MAX_VARYING_SLOTS],
    vc: [f32; MAX_VARYING_SLOTS],
}

impl Default for ClipScratch {
    fn default() -> Self {
        Self {
            poly: [[0.0; MAX_VERTEX_FLOATS]; MAX_CLIP_VERTS],
            scratch: [[0.0; MAX_VERTEX_FLOATS]; MAX_CLIP_VERTS],
            proj: [[0.0; 4]; MAX_CLIP_VERTS],
            va: [0.0; MAX_VARYING_SLOTS],
            vb: [0.0; MAX_VARYING_SLOTS],
            vc: [0.0; MAX_VARYING_SLOTS],
        }
    }
}

/// Reusable scratch buffers for tiled triangle binning and quad-batch rasterization.
pub struct Rasterizer {
    tris: Vec<PreparedTri>,
    vary: Vec<f32>,
    /// Per-tile triangle count (pass 1) and its exclusive prefix sum (pass 2).
    bin_counts: Vec<u32>,
    bin_offsets: Vec<u32>,
    bin_cursor: Vec<u32>,
    bin_tris: Vec<u32>,
    /// `[tx0, ty0, tx1, ty1]` tile range per prepared triangle.
    tri_tiles: Vec<[i32; 4]>,
    /// Packed `(f32_sort_key(z_min) << 32) | tri_index` entries, sorted when active.
    sort_a: Vec<u64>,
    /// Ping-pong buffer for the LSD radix sort passes.
    sort_b: Vec<u64>,
    /// True when `sort_a` holds the front-to-back triangle order for `build_bins`.
    sort_active: bool,
    /// Per-digit histograms for one radix pass, boxed to keep `Rasterizer` small.
    radix_counts: Box<[u32; 256]>,
    clip_scratch: Box<ClipScratch>,
    cache: TileCache,
    batch: Box<Batch>,
    native_kernel: Option<NativeFragKernel>,
    hiz: HizState,
    vrs_consts: VrsConsts,
    tile: Rect,
    /// Cap on one draw's scratch; `usize::MAX` disables the check.
    max_scratch_bytes: usize,
    /// True when the last draw was rejected for exceeding `max_scratch_bytes`.
    last_draw_oom: bool,
    /// True when line fragments may share the 16-lane VM batch (tested by the differential test).
    line_batching: bool,
    /// Per-draw cap on shaded point quads and line fragments.
    max_point_line_quads: usize,
    /// Context quality toggle: 2x2 variable-rate shading. Off unless `set_vrs_2x2` enables it.
    vrs_2x2: bool,
    /// Test-only: plane rows the last draw stored, proving the dirty-row elision.
    #[cfg(test)]
    store_rows_written: usize,
    /// Test-only: color rows the last draw loaded lazily on demand.
    #[cfg(test)]
    color_rows_loaded: u64,
    /// Test-only: tiles the last draw filled through the solid tile path.
    #[cfg(test)]
    solid_path_tiles: usize,
    /// Test-only: full quads the last draw wrote through the discard fast path.
    #[cfg(test)]
    discard_full_quads: usize,
    /// Test-only: raster passes this rasterizer has run, so a chunking test can count them.
    #[cfg(test)]
    pub(crate) raster_passes: u64,
    /// Test-only: forces the per-pixel untiled path as a differential reference.
    #[cfg(test)]
    force_untiled: bool,
    /// Test-only: disables the native fragment kernels so the VM is the reference.
    #[cfg(test)]
    force_vm: bool,
    /// Test-only: disables the SIMD `gl_FragDepth` flush as a differential reference.
    #[cfg(test)]
    force_scalar_frag_depth: bool,
    /// Test-only: disables the front-to-back `LESS` reorder so a differential test has a
    /// reference draw in the caller's original order.
    #[cfg(test)]
    front_to_back_sort: bool,
    /// Test-only: quad centres the last draw queued through 2x2 VRS.
    #[cfg(test)]
    vrs_quads_pushed: usize,
    /// Test-only: 2x2 sub-quads the last draw evaluated in the coarse VRS walk.
    #[cfg(test)]
    vrs_sub_quads: usize,
    /// Test-only: whole tiles the last draw skipped through the persistent 8x8 bound.
    #[cfg(test)]
    hiz_tiles_skipped: usize,
    /// Test-only: keeps the persistent bound across draws, so a benchmark can disable it.
    #[cfg(test)]
    persistent_hiz: bool,
    /// Test-only: forces the generic VRS super-quad path as a differential reference.
    #[cfg(test)]
    force_vrs_generic: bool,
    /// Test-only: quads that took the direct affine strip path.
    #[cfg(test)]
    direct_affine_quads: usize,
    /// Test-only: native fragment kernel evaluations that completed.
    #[cfg(test)]
    native_evals: u64,
    /// Test-only: batched `Rgba32F` target flushes that ran.
    #[cfg(test)]
    f32_fast_flushes: u64,
    /// Test-only: direct untiled `RGBA8` target flushes that ran.
    #[cfg(test)]
    rgba8_target_flushes: u64,
    /// Test-only: quads that passed the read-only depth early-Z walk.
    #[cfg(test)]
    read_only_zless_quads: usize,
}

impl Default for Rasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Rasterizer {
    #[inline(never)]
    pub fn new() -> Self {
        Self {
            tris: Vec::new(),
            vary: Vec::new(),
            bin_counts: Vec::new(),
            bin_offsets: Vec::new(),
            bin_cursor: Vec::new(),
            bin_tris: Vec::new(),
            tri_tiles: Vec::new(),
            sort_a: Vec::new(),
            sort_b: Vec::new(),
            sort_active: false,
            radix_counts: Box::new([0u32; 256]),
            clip_scratch: Box::default(),
            cache: TileCache {
                color: [[0; 4]; TILE_PIXELS],
                // Every read of the depth or Hi-Z planes follows a tile load that fills
                // them, so zero-init avoids the 4 KB `1.0` pattern temp on the shadow stack.
                depth: [0.0; TILE_PIXELS],
                stencil: [0; TILE_PIXELS],
                dirty_color: 0,
                dirty_depth: 0,
                dirty_stencil: 0,
                loaded_color: 0,
                hiz_max: [0.0; 16],
                hiz_valid: false,
                hiz_full: false,
                depth_clean: false,
                #[cfg(test)]
                corrupt_hiz: false,
                #[cfg(test)]
                hiz_skips: 0,
            },
            batch: Box::new(Batch {
                qx: [0; QUADS_PER_BATCH],
                qy: [0; QUADS_PER_BATCH],
                depth: [Lane4::zero(); QUADS_PER_BATCH],
                inv_w: [Lane4::zero(); QUADS_PER_BATCH],
                frag_x: [Lane4::zero(); QUADS_PER_BATCH],
                frag_y: [Lane4::zero(); QUADS_PER_BATCH],
                pc_x: [Lane4::zero(); QUADS_PER_BATCH],
                pc_y: [Lane4::zero(); QUADS_PER_BATCH],
                cov: 0,
                early_ok: 0,
                front: true,
                quads: 0,
                multi_tri: false,
                quad_keys: [0; QUADS_PER_BATCH],
                vrs_quads: 0,
                vrs_rows: 0,
                rows: 0,
                vrs_pos: [0; VRS_QUADS],
                vrs_mask: [0; VRS_QUADS],
                vrs_depth: [Lane4::zero(); VRS_QUADS],
                vrs_c1: [0.0; 4],
                vrs_c2: [0.0; 4],
                vrs_stage_c1: [0.0; 4],
                vrs_stage_c2: [0.0; 4],
                vrs_stage_start: 0,
                vrs_stage_len: 0,
                fs_in: Vec::new(),
                outs: [[Lane16::zero(); 4]; MAX_OUTS],
                tape_regs: [Lane16::zero(); 32],
                builtins: Box::new(FragmentBuiltins {
                    frag_coord_x: Lane16::zero(),
                    frag_coord_y: Lane16::zero(),
                    frag_coord_z: Lane16::zero(),
                    frag_coord_w: Lane16::zero(),
                    front_facing: Lane16::zero(),
                    point_coord_x: Lane16::zero(),
                    point_coord_y: Lane16::zero(),
                }),
                zero_builtins: Box::new(FragmentBuiltins {
                    frag_coord_x: Lane16::zero(),
                    frag_coord_y: Lane16::zero(),
                    frag_coord_z: Lane16::zero(),
                    frag_coord_w: Lane16::zero(),
                    front_facing: Lane16::zero(),
                    point_coord_x: Lane16::zero(),
                    point_coord_y: Lane16::zero(),
                }),
                line_a: [0.0; MAX_VERTEX_FLOATS],
                line_b: [0.0; MAX_VERTEX_FLOATS],
                line_vary: [0.0; MAX_VARYING_SLOTS],
                affine_row: [Lane4::zero(); MAX_VARYING_SLOTS],
                affine_base: [0.0; MAX_VARYING_SLOTS],
                affine_dx: [0.0; MAX_VARYING_SLOTS],
                affine_dy: [0.0; MAX_VARYING_SLOTS],
                affine_col_w2: [Lane4::zero(); AFFINE_COLS],
                affine_col_pw2: [Lane4::zero(); AFFINE_COLS],
                line_last: [(0, 0); 16],
                #[cfg(test)]
                last_line_batched: false,
            }),
            native_kernel: None,
            hiz: HizState {
                written: [0; 16],
                written_z: [0.0; 16],
                tri_blocks: 0,
                tainted: false,
            },
            vrs_consts: VrsConsts {
                ea: [Lane4::zero(); 3],
                eb: [Lane4::zero(); 3],
                ec: [Lane4::zero(); 3],
                eth: [Lane4::zero(); 3],
                zc: [Lane4::zero(); 3],
                inv_area: Lane4::zero(),
            },
            tile: Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            },
            max_scratch_bytes: usize::MAX,
            last_draw_oom: false,
            line_batching: true,
            max_point_line_quads: MAX_POINT_LINE_QUADS_PER_DRAW,
            vrs_2x2: false,
            #[cfg(test)]
            store_rows_written: 0,
            #[cfg(test)]
            color_rows_loaded: 0,
            #[cfg(test)]
            solid_path_tiles: 0,
            #[cfg(test)]
            discard_full_quads: 0,
            #[cfg(test)]
            raster_passes: 0,
            #[cfg(test)]
            force_untiled: false,
            #[cfg(test)]
            force_vm: false,
            #[cfg(test)]
            force_scalar_frag_depth: false,
            #[cfg(test)]
            front_to_back_sort: true,
            #[cfg(test)]
            vrs_quads_pushed: 0,
            #[cfg(test)]
            vrs_sub_quads: 0,
            #[cfg(test)]
            hiz_tiles_skipped: 0,
            #[cfg(test)]
            persistent_hiz: true,
            #[cfg(test)]
            force_vrs_generic: false,
            #[cfg(test)]
            direct_affine_quads: 0,
            #[cfg(test)]
            native_evals: 0,
            #[cfg(test)]
            f32_fast_flushes: 0,
            #[cfg(test)]
            rgba8_target_flushes: 0,
            #[cfg(test)]
            read_only_zless_quads: 0,
        }
    }
}

impl Rasterizer {
    /// Caps the scratch one draw may allocate. Defaults to unlimited.
    pub fn set_max_scratch_bytes(&mut self, max_bytes: usize) {
        self.max_scratch_bytes = max_bytes;
    }

    /// Enables 2x2 variable-rate shading: one shaded centre sample per quad, broadcast to
    /// the quad's covered pixels, while coverage and early-Z stay at native resolution.
    pub fn set_vrs_2x2(&mut self, enabled: bool) {
        self.vrs_2x2 = enabled;
    }

    /// True when the last `draw_primitives` call was rejected for exceeding the cap.
    pub fn last_draw_oom(&self) -> bool {
        self.last_draw_oom
    }

    /// Test hook: disables the batched line path so a differential test can compare it.
    #[cfg(test)]
    fn set_line_batching(&mut self, enabled: bool) {
        self.line_batching = enabled;
    }

    /// Test hook: shrinks the per-draw point/line work cap so truncation is cheap to reach.
    #[cfg(test)]
    fn set_max_point_line_quads(&mut self, max: usize) {
        self.max_point_line_quads = max;
    }

    /// Test hook: bypasses the tile cache so a differential test has a per-pixel reference.
    #[cfg(test)]
    fn set_force_untiled(&mut self, enabled: bool) {
        self.force_untiled = enabled;
    }

    /// Test hook: disables the native fragment kernels so a test can run the VM.
    #[cfg(test)]
    fn set_force_vm(&mut self, enabled: bool) {
        self.force_vm = enabled;
    }

    /// Test hook: disables the SIMD `gl_FragDepth` flush so a differential test can compare.
    #[cfg(test)]
    fn set_force_scalar_frag_depth(&mut self, enabled: bool) {
        self.force_scalar_frag_depth = enabled;
    }

    /// Test hook: turns the front-to-back `LESS` reorder off for a differential reference.
    #[cfg(test)]
    fn set_front_to_back_sort(&mut self, enabled: bool) {
        self.front_to_back_sort = enabled;
    }

    /// Test hook: keeps (or drops) the cross-draw 8x8 bound, so a benchmark can compare both.
    #[cfg(test)]
    fn set_persistent_hiz(&mut self, enabled: bool) {
        self.persistent_hiz = enabled;
    }

    /// Scratch bytes one prepared triangle adds: its record, tile range, varyings, sort entries.
    fn per_tri_scratch_bytes(vary_stride: usize) -> Option<usize> {
        let vary = vary_stride
            .checked_mul(3)?
            .checked_mul(core::mem::size_of::<f32>())?;
        core::mem::size_of::<PreparedTri>()
            .checked_add(core::mem::size_of::<[i32; 4]>())?
            .checked_add(vary)?
            .checked_add(SORT_BYTES_PER_TRI)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_primitives(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[ClipVertex],
        program: &CompiledProgram,
        fs_uniforms: &[f32],
        samplers: &dyn TextureSampler,
        state: &DrawState,
        target: &mut RenderTarget,
        vm: &mut ShaderVm,
    ) {
        // Fixed-size form: repack into the compact stride this program's varyings need.
        let slots = (program.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let mut compact = Vec::with_capacity(vertices.len().saturating_mul(stride));
        for vertex in vertices {
            compact.extend_from_slice(&vertex.clip);
            compact.push(vertex.point_size);
            compact.extend_from_slice(&vertex.varyings[..slots]);
        }
        self.draw_primitives_with(
            mode,
            &compact,
            stride,
            program,
            fs_uniforms,
            samplers,
            state,
            target,
            vm,
            None,
        )
    }

    /// `draw_primitives` with the fragment kernel `link_program` cached on the program, so a
    /// draw never re-runs recognition or allocates its register map.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_primitives_cached(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        program: &CompiledProgram,
        fs_uniforms: &[f32],
        samplers: &dyn TextureSampler,
        state: &DrawState,
        target: &mut RenderTarget,
        vm: &mut ShaderVm,
        kernel: Option<&NativeFragKernel>,
    ) {
        self.draw_primitives_with(
            mode,
            vertices,
            stride,
            program,
            fs_uniforms,
            samplers,
            state,
            target,
            vm,
            Some(kernel),
        )
    }

    /// Recognizes the draw's native kernel into the reusable slot without a stack copy.
    #[inline(never)]
    fn recognize_native_kernel(&mut self, program: &CompiledProgram, writes_color: bool) {
        self.native_kernel = recognize_fast_kernel(program, writes_color, true);
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn draw_primitives_with(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        program: &CompiledProgram,
        fs_uniforms: &[f32],
        samplers: &dyn TextureSampler,
        state: &DrawState,
        target: &mut RenderTarget,
        vm: &mut ShaderVm,
        preset_kernel: Option<Option<&NativeFragKernel>>,
    ) {
        self.last_draw_oom = false;
        #[cfg(test)]
        {
            self.store_rows_written = 0;
            self.color_rows_loaded = 0;
            self.solid_path_tiles = 0;
            self.discard_full_quads = 0;
            self.vrs_quads_pushed = 0;
            self.direct_affine_quads = 0;
            self.native_evals = 0;
            self.f32_fast_flushes = 0;
            self.rgba8_target_flushes = 0;
            self.read_only_zless_quads = 0;
            self.raster_passes += 1;
        }
        // `stride` is `5 + vary_stride` for the program, so a shorter buffer stores no vertex.
        if vertices.is_empty()
            || !(CLIP_HEADER_FLOATS..=MAX_VERTEX_FLOATS).contains(&stride)
            || vertices.len() < stride
            || target.width == 0
            || target.height == 0
        {
            return;
        }
        let Some(clip) = clip_rect(state, target) else {
            return;
        };
        let vary_stride = program.total_varying_slots as usize;
        if vary_stride > MAX_VARYING_SLOTS {
            return;
        }
        let writes_color = writes_any_color(state, target);
        // A `gl_FragDepth` shader decides depth per pixel, so no path may early-Z or pack
        // bytes for it; the draw falls through to the late-Z general flush instead.
        let frag_depth = program.fs.reflection.writes_frag_depth;
        #[cfg(test)]
        let force_vm = self.force_vm;
        #[cfg(not(test))]
        let force_vm = false;
        let force_opaque_alpha = state.force_opaque_alpha;
        let has_depth = target.depth.is_some();
        let has_stencil = target.stencil.is_some();
        let cache = CachePlan {
            color: writes_color,
            depth_load: state.depth.test_enabled && has_depth,
            depth_store: state.depth.test_enabled && state.depth.write_mask && has_depth,
            stencil_load: state.stencil.enabled && has_stencil,
            stencil_store: state.stencil.enabled && has_stencil && stencil_ops_write(state),
        };
        let color_outputs = effective_color_outputs(
            program.fs.reflection.color_output_count as usize,
            state,
            target,
        );
        let color_is_rgba8 = matches!(
            target.colors[0].as_ref(),
            Some(plane) if plane.format() == ColorFormat::Rgba8
        );
        let color_is_rgba32f = matches!(
            target.colors[0].as_ref(),
            Some(plane) if plane.format() == ColorFormat::Rgba32F
        );
        let single_f32 = color_is_rgba32f
            && writes_color
            && color_outputs == 1
            && state.draw_buffers[0] == Some(0);
        let fast_color = if !force_vm
            && writes_color
            && !program.fs.reflection.uses_discard
            && !frag_depth
            && state.draw_buffers[1..].iter().all(Option::is_none)
            && !single_f32
        {
            program.fs.reflection.trivial
        } else {
            None
        };
        let needs_depth = state.depth.test_enabled && has_depth;
        let stencil_on = state.stencil.enabled && has_stencil;
        // A `gl_FragDepth` draw cannot test depth before shading, so no early test runs.
        let has_pixel_test = (needs_depth || stencil_on) && !frag_depth;
        // The kernel runs on cached targets and single `Rgba32F` targets; stencil draws keep
        // the VM so their fail/zfail side effects stay on the existing paths.
        if frag_depth || stencil_on || force_vm {
            self.native_kernel = None;
        }
        let opaque_direct_color = !needs_depth
            && !stencil_on
            && !state.blend.enabled
            && state.color_mask == [true; 4]
            && color_outputs == 1
            && state.draw_buffers[0] == Some(0);
        let mut ctx_box = Box::new(DrawCtx {
            program,
            fs_uniforms,
            samplers,
            state,
            clip,
            height: target.height as f32,
            vary_stride,
            flat_mask: program.flat_varying_mask,
            uses_discard: program.fs.reflection.uses_discard,
            fast_color,
            fast_rgba: None,
            fast_packed: None,
            color_outputs,
            writes_color,
            has_depth,
            has_stencil,
            cache,
            builtin_mask: program.fs.reflection.builtin_mask,
            needs_depth,
            has_pixel_test,
            opaque_direct_color,
            color_is_rgba8,
            force_opaque_alpha,
            line_batching: self.line_batching,
            frag_depth,
            vrs_2x2: self.vrs_2x2,
        });
        ctx_box.fast_rgba = match fast_color {
            Some(TrivialFragment::ConstantColor(bits)) => Some(bits.map(f32::from_bits)),
            Some(TrivialFragment::UniformColor { uniform_offset }) => {
                let off = uniform_offset as usize;
                Some([
                    fs_uniforms.get(off).copied().unwrap_or(0.0),
                    fs_uniforms.get(off + 1).copied().unwrap_or(0.0),
                    fs_uniforms.get(off + 2).copied().unwrap_or(0.0),
                    fs_uniforms.get(off + 3).copied().unwrap_or(0.0),
                ])
            }
            _ => None,
        };
        ctx_box.fast_packed = ctx_box
            .fast_rgba
            .map(|rgba| force_alpha_packed(rgba.map(pack_u8), force_opaque_alpha));
        // The tile cache covers the common single-linear-RGBA8-attachment case, plus
        // depth-only FBOs (no color plane) whose triangles only write depth.
        let depth_only_target = target.colors.iter().all(Option::is_none);
        let triangle_mode = matches!(
            mode,
            PrimitiveMode::Triangles | PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan
        );
        let use_cache = !frag_depth
            && ((color_is_rgba8 && color_outputs <= 1 && state.draw_buffers[0] == Some(0))
                || (depth_only_target && triangle_mode && !writes_color && color_outputs == 0));
        #[cfg(test)]
        let use_cache = use_cache && !self.force_untiled;
        // Points, lines, and every cache-bypassing draw commit straight to the target,
        // so no tile of either plane is known clean afterwards.
        let tiled = use_cache
            && matches!(
                mode,
                PrimitiveMode::Triangles
                    | PrimitiveMode::TriangleStrip
                    | PrimitiveMode::TriangleFan
            );
        if !tiled {
            target.invalidate_all_clean();
            target.mark_frame_dirty_all();
        }
        self.batch.reset(vary_stride);
        // One `Raster` binding across all modes keeps the hot-path frame small.
        let mut raster;
        match mode {
            PrimitiveMode::Points => {
                raster = Raster::new(
                    &mut ctx_box,
                    &[],
                    &[],
                    &mut self.batch,
                    target,
                    None,
                    vm,
                    None,
                    &mut self.hiz,
                    &mut self.vrs_consts,
                    &mut self.tile,
                );
            }
            PrimitiveMode::Lines | PrimitiveMode::LineStrip | PrimitiveMode::LineLoop => {
                raster = Raster::new(
                    &mut ctx_box,
                    &[],
                    &[],
                    &mut self.batch,
                    target,
                    None,
                    vm,
                    None,
                    &mut self.hiz,
                    &mut self.vrs_consts,
                    &mut self.tile,
                );
            }
            PrimitiveMode::Triangles
            | PrimitiveMode::TriangleStrip
            | PrimitiveMode::TriangleFan => {
                let tiles_x = (clip.w + TILE_SIZE - 1) / TILE_SIZE;
                let tiles_y = (clip.h + TILE_SIZE - 1) / TILE_SIZE;
                let tile_count = (tiles_x * tiles_y).max(0) as usize;
                self.tris.clear();
                self.sort_active = false;
                self.vary.clear();
                self.tri_tiles.clear();
                self.bin_counts.clear();
                self.bin_counts.resize(tile_count, 0);
                let per_tri = Self::per_tri_scratch_bytes(vary_stride);
                let bin_counts_bytes = tile_count.saturating_mul(core::mem::size_of::<u32>());
                let max_tris = match per_tri {
                    Some(per) if per > 0 => {
                        self.max_scratch_bytes.saturating_sub(bin_counts_bytes) / per
                    }
                    _ => 0,
                };
                let vary_cap = max_tris
                    .checked_mul(vary_stride)
                    .and_then(|n| n.checked_mul(3))
                    .unwrap_or(usize::MAX);
                let oom = {
                    let clip_scratch = &mut *self.clip_scratch;
                    let ctx_ref: &DrawCtx = &ctx_box;
                    let mut binner = Binner {
                        ctx: ctx_ref,
                        tris: &mut self.tris,
                        vary: &mut self.vary,
                        bin_counts: &mut self.bin_counts,
                        tri_tiles: &mut self.tri_tiles,
                        tiles_x,
                        max_scratch_bytes: self.max_scratch_bytes,
                        tris_cap: max_tris,
                        vary_cap,
                        oom: false,
                    };
                    binner.emit_mode(mode, vertices, stride, clip_scratch);
                    binner.oom
                };
                if oom {
                    self.last_draw_oom = true;
                    return;
                }
                self.sort_front_to_back(state, program);
                self.build_bins(tile_count, tiles_x);
                if self.last_draw_oom {
                    return;
                }
                let kernel = if frag_depth || stencil_on || force_vm {
                    None
                } else {
                    if preset_kernel.is_none() {
                        self.recognize_native_kernel(program, writes_color);
                    }
                    // The link-time kernel assumes color is written, so a masked draw only
                    // needs depth.
                    match preset_kernel {
                        Some(kernel) if writes_color => kernel,
                        Some(kernel) => kernel.map(|_| &NativeFragKernel::DepthOnly),
                        None => self.native_kernel.as_ref(),
                    }
                };
                let cache = if use_cache {
                    Some(&mut self.cache)
                } else {
                    None
                };
                raster = Raster::new(
                    &mut ctx_box,
                    &self.tris,
                    &self.vary,
                    &mut self.batch,
                    target,
                    cache,
                    vm,
                    kernel,
                    &mut self.hiz,
                    &mut self.vrs_consts,
                    &mut self.tile,
                );
            }
        }
        #[cfg(test)]
        {
            raster.persistent_hiz = self.persistent_hiz;
            raster.force_scalar_frag_depth = self.force_scalar_frag_depth;
            raster.force_vrs_generic = self.force_vrs_generic;
        }
        let mut quad_budget = self.max_point_line_quads;
        let truncated = match mode {
            PrimitiveMode::Triangles
            | PrimitiveMode::TriangleStrip
            | PrimitiveMode::TriangleFan => {
                let tiles_x = (clip.w + TILE_SIZE - 1) / TILE_SIZE;
                raster.run(&self.bin_tris, &self.bin_offsets, tiles_x);
                #[cfg(test)]
                {
                    self.vrs_quads_pushed = raster.vrs_quads_pushed;
                    self.vrs_sub_quads = raster.vrs_sub_quads;
                    self.hiz_tiles_skipped = raster.hiz_tiles_skipped;
                    self.direct_affine_quads = raster.direct_affine_quads;
                    self.native_evals = raster.native_evals;
                    self.f32_fast_flushes = raster.f32_fast_flushes;
                }
                false
            }
            _ => {
                let code = usize::from(!matches!(mode, PrimitiveMode::Points));
                POINT_LINE_DRAW[code](&mut raster, mode, vertices, stride, &mut quad_budget)
            }
        };
        #[cfg(test)]
        {
            self.store_rows_written = raster.store_rows_written;
            self.color_rows_loaded = raster.color_rows_loaded;
            self.solid_path_tiles = raster.solid_path_tiles;
            self.discard_full_quads = raster.discard_full_quads;
            self.rgba8_target_flushes = raster.rgba8_target_flushes;
            self.read_only_zless_quads = raster.read_only_zless_quads;
        }
        if truncated {
            self.last_draw_oom = true;
        }
    }

    /// Sorts opaque `LESS` triangles nearest-first into `sort_a` so tile Hi-Z and early-Z
    /// reject occluded layers before shading. Strict `LESS` makes the winning pixel independent
    /// of order, and the stable sort keeps the original order for equal `z_min`, so coplanar
    /// ties still resolve to the first-drawn triangle exactly as before.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn sort_front_to_back(&mut self, state: &DrawState, program: &CompiledProgram) {
        #[cfg(test)]
        if !self.front_to_back_sort {
            self.sort_active = false;
            return;
        }
        if !state.depth.test_enabled
            || state.depth.func != CompareFunc::Less
            || !state.depth.write_mask
            || state.blend.enabled
            || state.stencil.enabled
            || program.fs.reflection.uses_discard
            || self.tris.len() < 8
        {
            self.sort_active = false;
            return;
        }
        let n = self.tris.len();
        self.sort_a.clear();
        self.sort_b.clear();
        if self.sort_a.try_reserve_exact(n).is_err() || self.sort_b.try_reserve_exact(n).is_err() {
            self.sort_active = false;
            return;
        }
        let mut first_key = 0u32;
        let mut prev_key = 0u32;
        let mut key_diff = 0u32;
        let mut already_sorted = true;
        for (idx, tri) in self.tris.iter().enumerate() {
            let key = f32_sort_key(tri.z[0].min(tri.z[1]).min(tri.z[2]));
            if idx == 0 {
                first_key = key;
                prev_key = key;
            } else {
                key_diff |= key ^ first_key;
                if key < prev_key {
                    already_sorted = false;
                }
                prev_key = key;
            }
            self.sort_a.push(((key as u64) << 32) | idx as u64);
        }
        if already_sorted {
            self.sort_a.clear();
            self.sort_b.clear();
            self.sort_active = false;
            return;
        }
        if n <= SORT_INSERTION_MAX {
            for i in 1..n {
                let Some(&cur) = self.sort_a.get(i) else {
                    continue;
                };
                let key = (cur >> 32) as u32;
                let mut j = i;
                while j > 0 {
                    let Some(&prev) = self.sort_a.get(j - 1) else {
                        break;
                    };
                    if (prev >> 32) as u32 <= key {
                        break;
                    }
                    if let Some(dst) = self.sort_a.get_mut(j) {
                        *dst = prev;
                    }
                    j -= 1;
                }
                if let Some(dst) = self.sort_a.get_mut(j) {
                    *dst = cur;
                }
            }
            self.sort_active = true;
            return;
        }
        self.sort_b.resize(n, 0);
        let mut src_is_a = true;
        let mut passes = 0u32;
        for shift in [0u32, 8, 16, 24] {
            if (key_diff >> shift) & 0xFF == 0 {
                continue;
            }
            self.radix_counts.fill(0);
            if src_is_a {
                radix_histogram(&self.sort_a, &mut self.radix_counts[..], shift);
            } else {
                radix_histogram(&self.sort_b, &mut self.radix_counts[..], shift);
            }
            let mut sum = 0u32;
            for slot in self.radix_counts.iter_mut() {
                let count = *slot;
                *slot = sum;
                sum += count;
            }
            if src_is_a {
                radix_scatter(
                    &self.sort_a,
                    &mut self.sort_b,
                    &mut self.radix_counts[..],
                    shift,
                );
            } else {
                radix_scatter(
                    &self.sort_b,
                    &mut self.sort_a,
                    &mut self.radix_counts[..],
                    shift,
                );
            }
            src_is_a = !src_is_a;
            passes += 1;
        }
        if passes % 2 == 1 {
            core::mem::swap(&mut self.sort_a, &mut self.sort_b);
        }
        self.sort_b.clear();
        self.sort_active = true;
    }

    /// Builds the flat CSR tile bins from the pass-1 counts and triangle tile ranges.
    fn build_bins(&mut self, tile_count: usize, tiles_x: i32) {
        let mut total = 0usize;
        let mut overflows = false;
        for &count in &self.bin_counts {
            match total.checked_add(count as usize) {
                Some(next) if next <= u32::MAX as usize => total = next,
                _ => {
                    overflows = true;
                    break;
                }
            }
        }
        if overflows || !self.bins_fit_scratch(total) {
            self.bin_offsets.clear();
            self.bin_cursor.clear();
            self.bin_tris.clear();
            self.last_draw_oom = true;
            return;
        }
        self.bin_offsets.clear();
        self.bin_offsets.push(0);
        let mut acc = 0u32;
        for &count in &self.bin_counts {
            // `total` fits `u32`, so every partial sum does too.
            acc += count;
            self.bin_offsets.push(acc);
        }
        self.bin_cursor.clear();
        self.bin_cursor
            .extend_from_slice(&self.bin_offsets[..tile_count]);
        self.bin_tris.clear();
        if self.bin_tris.try_reserve_exact(total).is_err() {
            self.bin_offsets.clear();
            self.bin_cursor.clear();
            self.last_draw_oom = true;
            return;
        }
        self.bin_tris.resize(total, 0);
        if self.sort_active {
            for &entry in &self.sort_a {
                let tri = entry as u32;
                if let Some(&range) = self.tri_tiles.get(tri as usize) {
                    scatter_tri_bins(
                        &mut self.bin_cursor,
                        &mut self.bin_tris,
                        tiles_x,
                        tri,
                        range,
                    );
                }
            }
        } else {
            for (tri, &range) in self.tri_tiles.iter().enumerate() {
                scatter_tri_bins(
                    &mut self.bin_cursor,
                    &mut self.bin_tris,
                    tiles_x,
                    tri as u32,
                    range,
                );
            }
        }
    }

    /// True when the live scratch, including `total` bin entries, fits the cap.
    fn bins_fit_scratch(&self, total: usize) -> bool {
        let bytes = (|| -> Option<usize> {
            let tris = self
                .tris
                .len()
                .checked_mul(core::mem::size_of::<PreparedTri>())?;
            let vary = self.vary.len().checked_mul(core::mem::size_of::<f32>())?;
            let tiles = self
                .tri_tiles
                .len()
                .checked_mul(core::mem::size_of::<[i32; 4]>())?;
            let counts = self
                .bin_counts
                .len()
                .checked_mul(core::mem::size_of::<u32>())?;
            let bins = total.checked_mul(core::mem::size_of::<u32>())?;
            let sort_a = self
                .sort_a
                .capacity()
                .checked_mul(core::mem::size_of::<u64>())?;
            let sort_b = self
                .sort_b
                .capacity()
                .checked_mul(core::mem::size_of::<u64>())?;
            tris.checked_add(vary)?
                .checked_add(tiles)?
                .checked_add(counts)?
                .checked_add(bins)?
                .checked_add(sort_a)?
                .checked_add(sort_b)
        })();
        matches!(bytes, Some(bytes) if bytes <= self.max_scratch_bytes)
    }
}

/// Clip-space position of one compact vertex.
#[inline]
fn vert_clip(v: &[f32]) -> [f32; 4] {
    [
        v.first().copied().unwrap_or(0.0),
        v.get(1).copied().unwrap_or(0.0),
        v.get(2).copied().unwrap_or(0.0),
        v.get(3).copied().unwrap_or(0.0),
    ]
}

/// `gl_PointSize` of one compact vertex.
#[inline]
fn vert_point_size(v: &[f32]) -> f32 {
    v.get(CLIP_HEADER_FLOATS - 1).copied().unwrap_or(1.0)
}

/// Varying `slot` of one compact vertex.
#[inline]
fn vert_varying(v: &[f32], slot: usize) -> f32 {
    v.get(CLIP_HEADER_FLOATS + slot).copied().unwrap_or(0.0)
}

/// One of the three clip planes the triangle clipper cuts against.
#[derive(Clone, Copy)]
enum ClipPlane {
    BehindEye,
    Near,
    Far,
}

/// Signed distance of one vertex to `plane`, preserving the original closure arithmetic.
#[inline(always)]
fn clip_plane_distance(plane: ClipPlane, v: &[f32]) -> f32 {
    match plane {
        ClipPlane::BehindEye => v.get(3).copied().unwrap_or(0.0) - EYE_CLIP_W,
        ClipPlane::Near => v.get(2).copied().unwrap_or(0.0) + v.get(3).copied().unwrap_or(0.0),
        ClipPlane::Far => v.get(3).copied().unwrap_or(0.0) - v.get(2).copied().unwrap_or(0.0),
    }
}

/// Half-space clip of a convex polygon, interpolating clip-space attributes linearly.
#[inline(never)]
fn clip_halfspace(
    poly: &ClipPoly,
    n: usize,
    stride: usize,
    out: &mut ClipPoly,
    plane: ClipPlane,
) -> usize {
    let mut m = 0usize;
    let n = n.min(MAX_CLIP_VERTS);
    for i in 0..n {
        let next = if i + 1 == n { 0 } else { i + 1 };
        let (Some(arow), Some(brow)) = (poly.get(i), poly.get(next)) else {
            continue;
        };
        let a = arow.get(..stride).unwrap_or(&[]);
        let b = brow.get(..stride).unwrap_or(&[]);
        let fa = clip_plane_distance(plane, a);
        let fb = clip_plane_distance(plane, b);
        if fa >= 0.0 {
            if let Some(dst) = out.get_mut(m) {
                for (d, &s) in dst.iter_mut().zip(a) {
                    *d = s;
                }
            }
            m += 1;
        }
        if (fa >= 0.0) != (fb >= 0.0) {
            let denom = fa - fb;
            if denom != 0.0 && m < MAX_CLIP_VERTS {
                if let Some(dst) = out.get_mut(m) {
                    lerp_vertex(a, b, fa / denom, dst);
                }
                m += 1;
            }
        }
        if m >= MAX_CLIP_VERTS {
            break;
        }
    }
    m
}

/// Interpolates every stored float of two vertices, clip position included.
fn lerp_vertex(a: &[f32], b: &[f32], t: f32, out: &mut [f32]) {
    for (dst, (&av, &bv)) in out.iter_mut().zip(a.iter().zip(b.iter())) {
        *dst = av + (bv - av) * t;
    }
}

/// Projects one clip-space vertex, or `None` when it is not in front of the eye.
fn project_clip(clip: [f32; 4], state: &DrawState, height: f32) -> Option<([f32; 2], f32, f32)> {
    let w = clip[3];
    if !w.is_finite() || w <= MIN_CLIP_W {
        return None;
    }
    let inv_w = 1.0 / w;
    let vp = state.viewport;
    let nx = clip[0] * inv_w;
    let ny = clip[1] * inv_w;
    let nz = clip[2] * inv_w;
    let sx = vp.x as f32 + (nx * 0.5 + 0.5) * vp.w as f32;
    let sy_top = height - (vp.y as f32 + (ny * 0.5 + 0.5) * vp.h as f32);
    let range = state.depth.range_far - state.depth.range_near;
    let sz = (nz * 0.5 + 0.5) * range + state.depth.range_near;
    Some(([sx, sy_top], sz, inv_w))
}

/// Projects a clipped vertex after lifting `w` to the eye plane. `lerp_vertex` rounds at the
/// endpoints' magnitude, so an eye-plane vertex can land on or below `MIN_CLIP_W` and would
/// otherwise drop the whole polygon it belongs to.
fn project_clipped_vertex(
    vertex: &[f32],
    state: &DrawState,
    height: f32,
) -> Option<([f32; 2], f32, f32)> {
    let mut clip = vert_clip(vertex);
    clip[3] = clip[3].max(EYE_CLIP_W);
    project_clip(clip, state, height)
}

/// Top-down pixel region covered by the viewport, target bounds, and scissor.
fn clip_rect(state: &DrawState, target: &RenderTarget) -> Option<Rect> {
    let vp = state.viewport;
    if vp.w <= 0 || vp.h <= 0 {
        return None;
    }
    let w = i64::from(target.width);
    let h = i64::from(target.height);
    let vx0 = i64::from(vp.x);
    let vx1 = vx0 + i64::from(vp.w);
    let vy0 = i64::from(vp.y);
    let vy1 = vy0 + i64::from(vp.h);
    let x0 = vx0.clamp(0, w);
    let x1 = vx1.clamp(0, w);
    let y0 = (h - vy1).clamp(0, h);
    let y1 = (h - vy0).clamp(0, h);
    let view = Rect {
        x: x0 as i32,
        y: y0 as i32,
        w: (x1 - x0).max(0) as i32,
        h: (y1 - y0).max(0) as i32,
    };
    if view.is_empty() {
        return None;
    }
    // `gl_scissor_to_topdown(None)` is the full target, so intersecting is unconditional.
    let region = view.intersect(target.gl_scissor_to_topdown(state.scissor));
    if region.is_empty() {
        None
    } else {
        Some(region)
    }
}

/// Highest shader output that reaches an attached plane, so a single-attachment target
/// keeps the one-output fast paths even when the shader declares more outputs.
fn effective_color_outputs(declared: usize, state: &DrawState, target: &RenderTarget) -> usize {
    let cap = declared.min(MAX_MRT_OUTPUTS);
    let mut outputs = 0;
    for (i, slot) in state.draw_buffers.iter().enumerate().take(cap) {
        let attached = match *slot {
            Some(att) => target.colors.get(att).is_some_and(Option::is_some),
            None => false,
        };
        if attached {
            outputs = i + 1;
        }
    }
    outputs.min(target.colors.len())
}

/// True when this draw can reach at least one color plane.
fn writes_any_color(state: &DrawState, target: &RenderTarget) -> bool {
    if !state.color_mask.iter().any(|m| *m) {
        return false;
    }
    state
        .draw_buffers
        .iter()
        .flatten()
        .any(|att| target.colors.get(*att).is_some_and(Option::is_some))
}

fn sanitize_depth(z: f32) -> f32 {
    if z.is_finite() {
        z.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Four-lane `sanitize_depth`: finite values clamp, NaN and infinities become 1.0.
/// A lane compare plus one select matches the scalar `is_finite` branch exactly.
#[inline(always)]
fn sanitize_depth_lane(z: Lane4) -> Lane4 {
    let one = Lane4::splat_f32(1.0);
    let finite = z.abs().lt(Lane4::splat_f32(f32::INFINITY));
    let clamped = z.max(Lane4::zero()).min(one);
    Lane4::select(finite, clamped, one)
}

/// Four-lane `resolve_frag_depth`: NaN keeps the sanitized interpolated depth, the
/// rest clamp to `0..=1`, matching the scalar branch and clamp bit for bit.
#[inline(always)]
fn resolve_frag_depth_lane(written: Lane4, interpolated: Lane4) -> Lane4 {
    let clamped = written.max(Lane4::zero()).min(Lane4::splat_f32(1.0));
    Lane4::select(written.ne(written), interpolated, clamped)
}

/// Four-lane `sanitize_depth` plus a bitmask of non-finite input lanes.
#[inline(always)]
fn sanitize_depth_lane_masked(z: Lane4) -> (Lane4, u32) {
    let one = Lane4::splat_f32(1.0);
    let finite = z.abs().lt(Lane4::splat_f32(f32::INFINITY));
    let clamped = z.max(Lane4::zero()).min(one);
    (
        Lane4::select(finite, clamped, one),
        (!finite.bitmask()) & 0xF,
    )
}

fn stencil_face(state: &DrawState, front: bool) -> &StencilFace {
    if front {
        &state.stencil.front
    } else {
        &state.stencil.back
    }
}

/// True when any stencil face can change the buffer, so a tile must write it back.
fn stencil_ops_write(state: &DrawState) -> bool {
    let writes = |f: &StencilFace| {
        f.fail != crate::target::StencilOp::Keep
            || f.zfail != crate::target::StencilOp::Keep
            || f.zpass != crate::target::StencilOp::Keep
    };
    writes(&state.stencil.front) || writes(&state.stencil.back)
}

/// Applies the stencil and depth tests, including the fail/zfail operations.
fn test_pixel(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
) -> bool {
    if state.stencil.enabled {
        if let Some(buf) = target.stencil.as_mut() {
            let face = stencil_face(state, front);
            let cur = buf[idx];
            if !stencil_test(face, cur) {
                buf[idx] = stencil_write(cur, face.fail.apply(cur, face.ref_val), face.write_mask);
                return false;
            }
        }
    }
    if state.depth.test_enabled {
        if let Some(buf) = target.depth.as_ref() {
            if !state.depth.func.test_f32(depth, buf[idx]) {
                if state.stencil.enabled {
                    if let Some(st) = target.stencil.as_mut() {
                        let face = stencil_face(state, front);
                        let cur = st[idx];
                        st[idx] = stencil_write(
                            cur,
                            face.zfail.apply(cur, face.ref_val),
                            face.write_mask,
                        );
                    }
                }
                return false;
            }
        }
    }
    true
}

/// Writes the stencil zpass and depth planes for a fragment that already passed the tests.
#[inline(always)]
fn write_pixel_planes(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
) {
    if state.stencil.enabled {
        if let Some(buf) = target.stencil.as_mut() {
            let face = stencil_face(state, front);
            let cur = buf[idx];
            buf[idx] = stencil_write(cur, face.zpass.apply(cur, face.ref_val), face.write_mask);
        }
    }
    if state.depth.test_enabled && state.depth.write_mask {
        if let Some(buf) = target.depth.as_mut() {
            buf[idx] = depth;
        }
    }
}

/// Slow color-output write: blending, masked writes, sRGB encode, or float planes.
/// Channel values arrive as bits so no XMM argument stays live across the plane calls.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_pixel_color_slow(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    i: usize,
    r_bits: u32,
    g_bits: u32,
    b_bits: u32,
    a_bits: u32,
) {
    let force = state.force_opaque_alpha;
    let mask = force_alpha_mask(state.color_mask, force);
    let Some(att) = state.draw_buffers.get(i).copied().flatten() else {
        return;
    };
    let Some(Some(plane)) = target.colors.get_mut(att) else {
        return;
    };
    let color = || {
        [
            f32::from_bits(r_bits),
            f32::from_bits(g_bits),
            f32::from_bits(b_bits),
            f32::from_bits(a_bits),
        ]
    };
    let (out, packed) = if state.blend.enabled {
        let dst = plane.read_rgba(idx);
        (
            force_alpha(blend_rgba(color(), dst, &state.blend), force),
            None,
        )
    } else if state.color_mask == [true; 4] {
        let c = color();
        (
            force_alpha(c, force),
            Some(force_alpha_packed(pack_u8x4(c), force)),
        )
    } else {
        (force_alpha(color(), force), None)
    };
    if let Some(packed) = packed {
        // Pre-packed linear bytes only apply to a linear plane; sRGB must encode.
        if let ColorPlane::Rgba8(px) = &mut *plane {
            if !px.srgb {
                let base = idx * 4;
                if let Some(dst) = px.bytes.get_mut(base..base + 4) {
                    for (d, s) in dst.iter_mut().zip(packed) {
                        *d = s;
                    }
                }
                return;
            }
        }
    }
    plane.write_rgba(idx, out, mask);
}

/// Fast linear-RGBA8 `Add` blend variants whose formulas mirror `blend_rgba`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LinearBlendKind {
    /// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`.
    SrcAlpha,
    /// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `ONE`/`ONE_MINUS_SRC_ALPHA`.
    AlphaOne,
    /// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `ZERO`/`ONE`.
    KeepAlpha,
    /// RGB and alpha `ONE`/`ONE_MINUS_SRC_ALPHA`.
    Premult,
    /// RGB and alpha `ONE`/`ONE`.
    OneOne,
    /// RGB and alpha `SRC_ALPHA`/`ONE`.
    SrcAlphaOne,
}

/// True for the additive `ONE`/`ONE` `Add` blend family on every channel.
#[inline(always)]
fn is_one_one_add_blend(blend: &BlendState) -> bool {
    blend.enabled
        && blend.eq_rgb == BlendEquation::Add
        && blend.eq_alpha == BlendEquation::Add
        && blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::One
        && blend.src_alpha == BlendFactor::One
        && blend.dst_alpha == BlendFactor::One
}

/// Recognizes the linear-RGBA8 `Add` blend families that `blend_linear_px` mirrors.
#[inline(always)]
fn linear_blend_kind(blend: &BlendState) -> Option<LinearBlendKind> {
    if blend.eq_rgb != BlendEquation::Add || blend.eq_alpha != BlendEquation::Add {
        return None;
    }
    match (
        blend.src_rgb,
        blend.dst_rgb,
        blend.src_alpha,
        blend.dst_alpha,
    ) {
        (
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
        ) => Some(LinearBlendKind::SrcAlpha),
        (
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::One,
            BlendFactor::OneMinusSrcAlpha,
        ) => Some(LinearBlendKind::AlphaOne),
        (
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::Zero,
            BlendFactor::One,
        ) => Some(LinearBlendKind::KeepAlpha),
        (
            BlendFactor::One,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::One,
            BlendFactor::OneMinusSrcAlpha,
        ) => Some(LinearBlendKind::Premult),
        (BlendFactor::One, BlendFactor::One, BlendFactor::One, BlendFactor::One) => {
            Some(LinearBlendKind::OneOne)
        }
        (BlendFactor::SrcAlpha, BlendFactor::One, BlendFactor::SrcAlpha, BlendFactor::One) => {
            Some(LinearBlendKind::SrcAlphaOne)
        }
        _ => None,
    }
}

/// Correctly rounded `x / 255` for the `0..=255` destination bytes, with no divider: `1/255`
/// is not representable, so the reciprocal multiply is corrected by its exact residual. Two
/// plain operations match `div_255` for every byte value without needing a scalar FMA.
#[inline(always)]
fn div_255_scalar(x: f32) -> f32 {
    let recip = 1.0 / 255.0;
    let approx = x * recip;
    let residual = x - approx * 255.0;
    approx + residual * recip
}

/// Direct linear-RGBA8 `Add` blend for one pixel, matching `blend_rgba` then
/// `ColorPlane::write_rgba` bit for bit for every `LinearBlendKind`.
#[inline(always)]
fn blend_linear_px(dst: [u8; 4], src: [f32; 4], kind: LinearBlendKind) -> [u8; 4] {
    let d = [
        div_255_scalar(dst[0] as f32),
        div_255_scalar(dst[1] as f32),
        div_255_scalar(dst[2] as f32),
        div_255_scalar(dst[3] as f32),
    ];
    let (sr, sg, sb, sa) = (src[0], src[1], src[2], src[3]);
    let inv = 1.0 - sa;
    let out = match kind {
        LinearBlendKind::SrcAlpha => [
            sr * sa + d[0] * inv,
            sg * sa + d[1] * inv,
            sb * sa + d[2] * inv,
            sa * sa + d[3] * inv,
        ],
        LinearBlendKind::AlphaOne => [
            sr * sa + d[0] * inv,
            sg * sa + d[1] * inv,
            sb * sa + d[2] * inv,
            sa * 1.0 + d[3] * inv,
        ],
        LinearBlendKind::KeepAlpha => [
            sr * sa + d[0] * inv,
            sg * sa + d[1] * inv,
            sb * sa + d[2] * inv,
            sa * 0.0 + d[3] * 1.0,
        ],
        LinearBlendKind::Premult => [
            sr + d[0] * inv,
            sg + d[1] * inv,
            sb + d[2] * inv,
            sa + d[3] * inv,
        ],
        LinearBlendKind::OneOne => [sr + d[0], sg + d[1], sb + d[2], sa + d[3]],
        LinearBlendKind::SrcAlphaOne => [
            sr * sa + d[0],
            sg * sa + d[1],
            sb * sa + d[2],
            sa * sa + d[3],
        ],
    };
    [
        pack_u8(out[0]),
        pack_u8(out[1]),
        pack_u8(out[2]),
        pack_u8(out[3]),
    ]
}

/// One destination channel of a packed RGBA8 quad as `0.0..=255.0` float lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn dst_channel(words: [u32; 4], shift: u32) -> Lane4 {
    let v = i32x4(
        words[0] as i32,
        words[1] as i32,
        words[2] as i32,
        words[3] as i32,
    );
    let c = v128_and(i32x4_shr(v, shift), i32x4_splat(0xFF));
    Lane4(f32x4_convert_u32x4(c))
}

/// One destination channel of a packed RGBA8 quad as `0.0..=255.0` float lanes.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn dst_channel(words: [u32; 4], shift: u32) -> Lane4 {
    Lane4::from_f32s(
        ((words[0] >> shift) & 0xFF) as f32,
        ((words[1] >> shift) & 0xFF) as f32,
        ((words[2] >> shift) & 0xFF) as f32,
        ((words[3] >> shift) & 0xFF) as f32,
    )
}

/// One RGB channel of `blend_linear_px`, specialized on the blend family at compile time.
#[inline(always)]
fn blend_target_channel<const KIND: u8>(src: Lane4, sa: Lane4, d: Lane4, inv: Lane4) -> Lane4 {
    if KIND == 1 || KIND == 2 || KIND == 3 {
        src.mul(sa).add(d.mul(inv))
    } else if KIND == 4 {
        src.add(d.mul(inv))
    } else if KIND == 5 {
        src.add(d)
    } else {
        src.mul(sa).add(d)
    }
}

/// The alpha channel of `blend_linear_px`, specialized on the blend family at compile time.
#[inline(always)]
fn blend_target_alpha<const KIND: u8>(sa: Lane4, d: Lane4, inv: Lane4) -> Lane4 {
    if KIND == 1 {
        sa.mul(sa).add(d.mul(inv))
    } else if KIND == 2 {
        sa.mul(Lane4::splat_f32(1.0)).add(d.mul(inv))
    } else if KIND == 3 {
        sa.mul(Lane4::zero()).add(d.mul(Lane4::splat_f32(1.0)))
    } else if KIND == 4 {
        sa.add(d.mul(inv))
    } else if KIND == 5 {
        sa.add(d)
    } else {
        sa.mul(sa).add(d)
    }
}

/// One four-pixel quad of the untiled linear-RGBA8 flush as packed words, matching
/// `blend_linear_px` bit for bit. `KIND` is `0` opaque, else the blend order plus one.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_target_quad_kind<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [u32; 4],
    alpha_or: u32,
) -> [u32; 4] {
    if KIND == 0 {
        return pack_rgba8_quad_or_words(sr, sg, sb, sa, alpha_or);
    }
    let inv = Lane4::splat_f32(1.0).sub(sa);
    let r = blend_target_channel::<KIND>(sr, sa, div_255(dst_channel(dst, 0)), inv);
    let mut packed = pack_u8_lanes(r);
    let g = blend_target_channel::<KIND>(sg, sa, div_255(dst_channel(dst, 8)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(g), 8));
    let b = blend_target_channel::<KIND>(sb, sa, div_255(dst_channel(dst, 16)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(b), 16));
    let a = blend_target_alpha::<KIND>(sa, div_255(dst_channel(dst, 24)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(a), 24));
    let packed = v128_or(packed, i32x4_splat(alpha_or as i32));
    [
        i32x4_extract_lane::<0>(packed) as u32,
        i32x4_extract_lane::<1>(packed) as u32,
        i32x4_extract_lane::<2>(packed) as u32,
        i32x4_extract_lane::<3>(packed) as u32,
    ]
}

/// One four-pixel quad of the untiled linear-RGBA8 flush as packed words, matching
/// `blend_linear_px` bit for bit. `KIND` is `0` opaque, else the blend order plus one.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn blend_target_quad_kind<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [u32; 4],
    alpha_or: u32,
) -> [u32; 4] {
    if KIND == 0 {
        return pack_rgba8_quad_or_words(sr, sg, sb, sa, alpha_or);
    }
    let inv = Lane4::splat_f32(1.0).sub(sa);
    let r = blend_target_channel::<KIND>(sr, sa, div_255(dst_channel(dst, 0)), inv);
    let g = blend_target_channel::<KIND>(sg, sa, div_255(dst_channel(dst, 8)), inv);
    let b = blend_target_channel::<KIND>(sb, sa, div_255(dst_channel(dst, 16)), inv);
    let a = blend_target_alpha::<KIND>(sa, div_255(dst_channel(dst, 24)), inv);
    pack_rgba8_quad_or_words(r, g, b, a, alpha_or)
}

/// Writes one color output `i` of a fragment that already passed the tests.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_pixel_color(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    i: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    if !state.blend.enabled && state.color_mask == [true; 4] {
        let Some(att) = state.draw_buffers.get(i).copied().flatten() else {
            return;
        };
        let Some(Some(plane)) = target.colors.get_mut(att) else {
            return;
        };
        match &mut *plane {
            ColorPlane::Rgba8(px) if !px.srgb => {
                let packed = force_alpha_packed(pack_u8x4([r, g, b, a]), state.force_opaque_alpha);
                let base = idx * 4;
                if let Some(dst) = px.bytes.get_mut(base..base + 4) {
                    for (d, s) in dst.iter_mut().zip(packed) {
                        *d = s;
                    }
                }
                return;
            }
            ColorPlane::Rgba32F(floats) => {
                let out = force_alpha([r, g, b, a], state.force_opaque_alpha);
                let base = idx * 4;
                if let Some(dst) = floats.get_mut(base..base + 4) {
                    for (slot, value) in dst.iter_mut().zip(out) {
                        *slot = value;
                    }
                }
                return;
            }
            _ => {}
        }
    } else if state.blend.enabled && state.color_mask == [true; 4] {
        if let Some(kind) = linear_blend_kind(&state.blend) {
            let Some(att) = state.draw_buffers.get(i).copied().flatten() else {
                return;
            };
            let Some(Some(plane)) = target.colors.get_mut(att) else {
                return;
            };
            if let ColorPlane::Rgba8(px) = &mut *plane {
                if !px.srgb {
                    let base = idx * 4;
                    if let Some(dst) = px.bytes.get_mut(base..base + 4) {
                        let mut cur = [0u8; 4];
                        cur.copy_from_slice(dst);
                        let out = blend_linear_px(cur, [r, g, b, a], kind);
                        let out = force_alpha_packed(out, state.force_opaque_alpha);
                        dst.copy_from_slice(&out);
                    }
                    return;
                }
            }
        }
    }
    write_pixel_color_slow(
        state,
        target,
        idx,
        i,
        r.to_bits(),
        g.to_bits(),
        b.to_bits(),
        a.to_bits(),
    );
}

/// Commits a fragment that already passed the tests: stencil zpass, depth, and color.
#[allow(clippy::too_many_arguments)]
fn write_pixel(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
    colors: &[[f32; 4]; MAX_MRT_OUTPUTS],
    color_count: usize,
) {
    write_pixel_planes(state, target, idx, depth, front);
    for (i, color) in colors.iter().enumerate().take(color_count) {
        write_pixel_color(
            state, target, idx, i, color[0], color[1], color[2], color[3],
        );
    }
}

/// Single-output untiled commit: scalar color, outlined so its slice checks stay out.
/// Floats arrive as bits so the entry stack check keeps no XMM argument live.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_pixel_one(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth_bits: u32,
    front: bool,
    r_bits: u32,
    g_bits: u32,
    b_bits: u32,
    a_bits: u32,
    color_count: usize,
) {
    write_pixel_planes(state, target, idx, f32::from_bits(depth_bits), front);
    if color_count != 0 {
        write_pixel_color(
            state,
            target,
            idx,
            0,
            f32::from_bits(r_bits),
            f32::from_bits(g_bits),
            f32::from_bits(b_bits),
            f32::from_bits(a_bits),
        );
    }
}

/// One color output of one batch lane, as scalar channels with no array in the caller.
#[inline(always)]
fn batch_out_rgba(batch: &Batch, o: usize, lane: usize) -> (f32, f32, f32, f32) {
    let Some(row) = batch.outs.get(o) else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    (
        lane16_of(&row[0], lane),
        lane16_of(&row[1], lane),
        lane16_of(&row[2], lane),
        lane16_of(&row[3], lane),
    )
}

/// One attachment write, outlined so `write_pixel_mrt` keeps one copy of the path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_pixel_att(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    i: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    write_pixel_color(state, target, idx, i, r, g, b, a);
}

/// Writes two pixels of one `Rgba32F` row from a shared pixel colour, with one bounds
/// check per row; the split `[f32; 4]` assignments lower to two `v128.store`s.
#[inline(always)]
fn store_f32_row_pair(floats: &mut [f32], top: usize, color: [f32; 4]) {
    let Some(dst) = floats.get_mut(top..top + 8) else {
        return;
    };
    let (lo, hi) = dst.split_at_mut(4);
    let (Ok(lo), Ok(hi)) = (<&mut [f32; 4]>::try_from(lo), <&mut [f32; 4]>::try_from(hi)) else {
        return;
    };
    *lo = color;
    *hi = color;
}

/// Writes two distinct pixels of one `Rgba32F` row with one bounds check for the row.
#[inline(always)]
fn store_f32_row_pair2(floats: &mut [f32], top: usize, first: [f32; 4], second: [f32; 4]) {
    let Some(dst) = floats.get_mut(top..top + 8) else {
        return;
    };
    let (lo, hi) = dst.split_at_mut(4);
    let (Ok(lo), Ok(hi)) = (<&mut [f32; 4]>::try_from(lo), <&mut [f32; 4]>::try_from(hi)) else {
        return;
    };
    *lo = first;
    *hi = second;
}

/// Adds a shared pixel colour to two pixels of one `Rgba32F` row, replacing alpha with
/// `one` where `mask` is set. One bounds check per row and one vector add per pixel.
#[inline(always)]
fn add_f32_row_pair(floats: &mut [f32], top: usize, color: Lane4, mask: Lane4, one: Lane4) {
    let Some(dst) = floats.get_mut(top..top + 8) else {
        return;
    };
    let (lo, hi) = dst.split_at_mut(4);
    let (Ok(lo), Ok(hi)) = (<&mut [f32; 4]>::try_from(lo), <&mut [f32; 4]>::try_from(hi)) else {
        return;
    };
    let p0 = Lane4::select(
        mask,
        one,
        color.add(Lane4::from_f32s(lo[0], lo[1], lo[2], lo[3])),
    );
    let p1 = Lane4::select(
        mask,
        one,
        color.add(Lane4::from_f32s(hi[0], hi[1], hi[2], hi[3])),
    );
    *lo = p0.to_f32s();
    *hi = p1.to_f32s();
}

/// Writes two adjacent depth values of one row, with one bounds check for the pair.
#[inline(always)]
fn store_depth_row2(buf: &mut [f32], top: usize, z0: f32, z1: f32) {
    let Some(dst) = buf.get_mut(top..top + 2) else {
        return;
    };
    let Ok(dst) = <&mut [f32; 2]>::try_from(dst) else {
        return;
    };
    *dst = [z0, z1];
}

/// Partial-mask or out-of-bounds VRS `Rgba32F` quad, outlined so the full-quad fast path
/// keeps a small frame and no spills.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_f32_partial(
    batch: &Batch,
    q: usize,
    floats: &mut [f32],
    mut depth: Option<&mut [f32]>,
    width: usize,
    height: usize,
    additive: bool,
    force: bool,
) {
    let m = vrs_mask_ok(batch.vrs_mask[q]);
    if m == 0 {
        return;
    }
    let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
    let slot = (q >> 2) & QUAD_MASK;
    let lane = q & 3;
    let color = [
        lane_of(batch.outs[0][0].0[slot], lane),
        lane_of(batch.outs[0][1].0[slot], lane),
        lane_of(batch.outs[0][2].0[slot], lane),
        lane_of(batch.outs[0][3].0[slot], lane),
    ];
    let zs = sanitize_depth_lane(batch.vrs_depth[q]).to_f32s();
    let in_bounds =
        px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
    let base = if in_bounds {
        py0 as usize * width + px0 as usize
    } else {
        0
    };
    let mut bits = m;
    while bits != 0 {
        let li = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        let at = if in_bounds {
            base + (li >> 1) * width + (li & 1)
        } else {
            let px = px0 + (li as i32 & 1);
            let py = py0 + (li as i32 >> 1);
            if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                continue;
            }
            py as usize * width + px as usize
        };
        if let Some(buf) = depth.as_deref_mut() {
            if let Some(slot) = buf.get_mut(at) {
                *slot = zs[li & 3];
            }
        }
        store_f32_pixel(floats, at * 4, color, additive, force);
    }
}

/// Full-quad MRT depth loop, kept out of line so the flush dispatcher keeps one frame.
fn flush_mrt_depth_loop(
    batch: &Batch,
    alive_bits: u32,
    early: u32,
    buf: &mut [f32],
    width: usize,
    height: usize,
) {
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let lane0 = ql * 4;
        let m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
        if m == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        if m == 0xF && in_bounds {
            let base = py0 as usize * width + px0 as usize;
            let zs = sanitize_depth_lane(batch.depth[ql]).to_f32s();
            store_depth_row2(buf, base, zs[0], zs[1]);
            store_depth_row2(buf, base + width, zs[2], zs[3]);
            continue;
        }
        flush_mrt_depth_partial(batch, q, alive_bits, early, buf, width);
    }
}

fn flush_mrt_depth_loop_entry(
    batch: &Batch,
    alive_bits: u32,
    early: u32,
    buf: &mut [f32],
    width: usize,
    height: usize,
) {
    flush_mrt_depth_loop(batch, alive_bits, early, buf, width, height);
}

type MrtDepthLoopFn = for<'a, 'b> fn(&'a Batch, u32, u32, &'b mut [f32], usize, usize);
const MRT_DEPTH_LOOP: [MrtDepthLoopFn; 2] = [flush_mrt_depth_loop, flush_mrt_depth_loop_entry];

/// Full-quad `Rgba32F` MRT loop, kept out of line so the flush dispatcher keeps one frame.
fn flush_mrt_rgba32f_loop(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    floats: &mut [f32],
    width: usize,
    height: usize,
) {
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let lane0 = ql * 4;
        let m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
        if m == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        if m == 0xF && in_bounds {
            let base = py0 as usize * width + px0 as usize;
            let [c0, c1, c2, c3] = Lane4::transpose4([
                batch.outs[i][0].0[ql],
                batch.outs[i][1].0[ql],
                batch.outs[i][2].0[ql],
                batch.outs[i][3].0[ql],
            ]);
            store_f32_row_pair2(floats, base * 4, c0.to_f32s(), c1.to_f32s());
            store_f32_row_pair2(floats, (base + width) * 4, c2.to_f32s(), c3.to_f32s());
            continue;
        }
        flush_mrt_rgba32f_partial(batch, i, q, alive_bits, early, floats, width);
    }
}

fn flush_mrt_rgba32f_loop_entry(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    floats: &mut [f32],
    width: usize,
    height: usize,
) {
    flush_mrt_rgba32f_loop(batch, i, alive_bits, early, floats, width, height);
}

type MrtRgba32fLoopFn = for<'a, 'b> fn(&'a Batch, usize, u32, u32, &'b mut [f32], usize, usize);
const MRT_RGBA32F_LOOP: [MrtRgba32fLoopFn; 2] =
    [flush_mrt_rgba32f_loop, flush_mrt_rgba32f_loop_entry];

/// Full-quad `Rgba8` MRT loop, kept out of line so the flush dispatcher keeps one frame.
fn flush_mrt_rgba8_loop(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    bytes: &mut [u8],
    width: usize,
    height: usize,
) {
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let lane0 = ql * 4;
        let m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
        if m == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        if m == 0xF && in_bounds {
            let w = pack_rgba8_quad_or_words(
                batch.outs[i][0].0[ql],
                batch.outs[i][1].0[ql],
                batch.outs[i][2].0[ql],
                batch.outs[i][3].0[ql],
                0,
            );
            let base = py0 as usize * width + px0 as usize;
            let top = (u64::from(w[1]) << 32) | u64::from(w[0]);
            let bot = (u64::from(w[3]) << 32) | u64::from(w[2]);
            let top_base = base * 4;
            if let Some(dst) = bytes.get_mut(top_base..top_base + 8) {
                dst.copy_from_slice(&top.to_le_bytes());
            }
            let bot_base = (base + width) * 4;
            if let Some(dst) = bytes.get_mut(bot_base..bot_base + 8) {
                dst.copy_from_slice(&bot.to_le_bytes());
            }
            continue;
        }
        flush_mrt_rgba8_partial(batch, i, q, alive_bits, early, bytes, width);
    }
}

fn flush_mrt_rgba8_loop_entry(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    bytes: &mut [u8],
    width: usize,
    height: usize,
) {
    flush_mrt_rgba8_loop(batch, i, alive_bits, early, bytes, width, height);
}

type MrtRgba8LoopFn = for<'a, 'b> fn(&'a Batch, usize, u32, u32, &'b mut [u8], usize, usize);
const MRT_RGBA8_LOOP: [MrtRgba8LoopFn; 2] = [flush_mrt_rgba8_loop, flush_mrt_rgba8_loop_entry];

/// Partial-mask or out-of-bounds MRT depth quad, outlined from the full-quad flush.
#[cold]
#[inline(never)]
fn flush_mrt_depth_partial(
    batch: &Batch,
    q: usize,
    alive_bits: u32,
    early: u32,
    buf: &mut [f32],
    width: usize,
) {
    let ql = q & QUAD_MASK;
    let lane0 = ql * 4;
    let mut m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let zs = sanitize_depth_lane(batch.depth[ql]).to_f32s();
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px < 0 || py < 0 {
            continue;
        }
        let idx = py as usize * width + px as usize;
        if let Some(slot) = buf.get_mut(idx) {
            *slot = zs[li];
        }
    }
}

/// Partial-mask or out-of-bounds `Rgba32F` MRT quad, outlined from the full-quad flush.
#[cold]
#[inline(never)]
fn flush_mrt_rgba32f_partial(
    batch: &Batch,
    i: usize,
    q: usize,
    alive_bits: u32,
    early: u32,
    floats: &mut [f32],
    width: usize,
) {
    let ql = q & QUAD_MASK;
    let lane0 = ql * 4;
    let mut m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let rs = batch.outs[i][0].0[ql].to_f32s();
    let gs = batch.outs[i][1].0[ql].to_f32s();
    let bs = batch.outs[i][2].0[ql].to_f32s();
    let as_ = batch.outs[i][3].0[ql].to_f32s();
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px < 0 || py < 0 {
            continue;
        }
        let idx = py as usize * width + px as usize;
        let base = idx * 4;
        if let Some(dst) = floats.get_mut(base..base + 4) {
            dst[0] = rs[li];
            dst[1] = gs[li];
            dst[2] = bs[li];
            dst[3] = as_[li];
        }
    }
}

/// Partial-mask or out-of-bounds `Rgba8` MRT quad, outlined from the full-quad flush.
#[cold]
#[inline(never)]
fn flush_mrt_rgba8_partial(
    batch: &Batch,
    i: usize,
    q: usize,
    alive_bits: u32,
    early: u32,
    bytes: &mut [u8],
    width: usize,
) {
    let ql = q & QUAD_MASK;
    let lane0 = ql * 4;
    let mut m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let w = pack_rgba8_quad_or_words(
        batch.outs[i][0].0[ql],
        batch.outs[i][1].0[ql],
        batch.outs[i][2].0[ql],
        batch.outs[i][3].0[ql],
        0,
    );
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px < 0 || py < 0 {
            continue;
        }
        let idx = py as usize * width + px as usize;
        let base = idx * 4;
        if let Some(dst) = bytes.get_mut(base..base + 4) {
            dst.copy_from_slice(&w[li].to_le_bytes());
        }
    }
}

/// Stores one `Rgba32F` pixel directly, adding the destination for additive blends.
/// The `[f32; 4]` assignment lowers to one `v128.load`/`v128.store` pair on wasm.
#[inline(always)]
fn store_f32_pixel(floats: &mut [f32], base: usize, src: [f32; 4], additive: bool, force: bool) {
    let Some(dst) = floats.get_mut(base..base + 4) else {
        return;
    };
    let Ok(dst) = <&mut [f32; 4]>::try_from(dst) else {
        return;
    };
    let mut out = if additive {
        let cur = *dst;
        [
            src[0] + cur[0],
            src[1] + cur[1],
            src[2] + cur[2],
            src[3] + cur[3],
        ]
    } else {
        src
    };
    if force {
        out[3] = 1.0;
    }
    *dst = out;
}

/// MRT untiled commit: reads the lane's outputs from the batch, outlined for clean codegen.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_pixel_mrt(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
    batch: &Batch,
    lane: usize,
    color_count: usize,
) {
    write_pixel_planes(state, target, idx, depth, front);
    if color_count > 0 {
        let (r, g, b, a) = batch_out_rgba(batch, 0, lane);
        write_pixel_att(state, target, idx, 0, r, g, b, a);
    }
    if color_count > 1 {
        let (r, g, b, a) = batch_out_rgba(batch, 1, lane);
        write_pixel_att(state, target, idx, 1, r, g, b, a);
    }
    if color_count > 2 {
        let (r, g, b, a) = batch_out_rgba(batch, 2, lane);
        write_pixel_att(state, target, idx, 2, r, g, b, a);
    }
    if color_count > 3 {
        let (r, g, b, a) = batch_out_rgba(batch, 3, lane);
        write_pixel_att(state, target, idx, 3, r, g, b, a);
    }
}

/// Tile-cache variant of `test_pixel`; absent target planes are skipped.
#[inline(always)]
fn test_pixel_cache(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    depth: f32,
    front: bool,
) -> bool {
    let idx = idx & TILE_MASK;
    let state = ctx.state;
    if state.stencil.enabled && ctx.has_stencil {
        let face = stencil_face(state, front);
        let cur = cache.stencil[idx];
        if !stencil_test(face, cur) {
            if face.fail != StencilOp::Keep && face.write_mask != 0 {
                cache.stencil[idx] =
                    stencil_write(cur, face.fail.apply(cur, face.ref_val), face.write_mask);
                cache.mark_stencil(idx);
            }
            return false;
        }
    }
    if state.depth.test_enabled
        && ctx.has_depth
        && !state.depth.func.test_f32(depth, cache.depth[idx])
    {
        if state.stencil.enabled && ctx.has_stencil {
            let face = stencil_face(state, front);
            if face.zfail != StencilOp::Keep && face.write_mask != 0 {
                let cur = cache.stencil[idx];
                cache.stencil[idx] =
                    stencil_write(cur, face.zfail.apply(cur, face.ref_val), face.write_mask);
                cache.mark_stencil(idx);
            }
        }
        return false;
    }
    true
}

/// Applies one stencil zpass op to a cache pixel without changing the dirty row bits.
#[inline(always)]
fn stencil_zpass_at(cache: &mut TileCache, face: &StencilFace, idx: usize) {
    let cur = cache.stencil[idx];
    let next = face.zpass.apply(cur, face.ref_val);
    cache.stencil[idx] = stencil_write(cur, next, face.write_mask);
}

/// Applies a cached stencil zpass to the lanes in `qm` of one quad; cold since most draws
/// leave the stencil write mask at zero.
#[cold]
#[inline(never)]
fn flush_cached_stencil_masked(
    cache: &mut TileCache,
    face: &StencilFace,
    qx: i32,
    qy: i32,
    tile: Rect,
    qm: u32,
) {
    let mut m = qm;
    while m != 0 {
        let i = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = qx + (i as i32 & 1);
        let py = qy + (i as i32 >> 1);
        let idx = ((py - tile.y) as usize * TILE_STRIDE + (px - tile.x) as usize) & TILE_MASK;
        stencil_zpass_at(cache, face, idx);
    }
}

/// Stencil zpass and depth write for a fragment that already passed the tests.
#[inline(always)]
fn cache_commit_planes(ctx: &DrawCtx, cache: &mut TileCache, idx: usize, depth: f32, front: bool) {
    let idx = idx & TILE_MASK;
    let state = ctx.state;
    if state.stencil.enabled && ctx.has_stencil {
        let face = stencil_face(state, front);
        if face.zpass != StencilOp::Keep && face.write_mask != 0 {
            let cur = cache.stencil[idx];
            cache.stencil[idx] =
                stencil_write(cur, face.zpass.apply(cur, face.ref_val), face.write_mask);
            cache.mark_stencil(idx);
        }
    }
    if state.depth.test_enabled && state.depth.write_mask && ctx.has_depth {
        cache.depth[idx] = depth;
        cache.mark_depth(idx);
    }
}

#[inline(always)]
fn cache_read_rgba(cache: &TileCache, idx: usize) -> [f32; 4] {
    div_255(Lane4::from_u8x4(cache.color[idx & TILE_MASK])).to_f32s()
}

/// Byte mask of the channels a write leaves untouched (`0xFF` for disabled lanes).
#[inline(always)]
fn color_mask_keep(mask: [bool; 4]) -> u32 {
    u32::from_le_bytes([
        if mask[0] { 0 } else { 0xFF },
        if mask[1] { 0 } else { 0xFF },
        if mask[2] { 0 } else { 0xFF },
        if mask[3] { 0 } else { 0xFF },
    ])
}

/// Branchless masked write of one RGBA8 pixel into the tile cache.
#[inline(always)]
fn cache_write_rgba(cache: &mut TileCache, idx: usize, rgba: [f32; 4], mask: [bool; 4]) {
    cache.mark_color(idx);
    let px = &mut cache.color[idx & TILE_MASK];
    let src = u32::from_le_bytes(pack_u8x4(rgba));
    let keep = color_mask_keep(mask);
    let dst = u32::from_le_bytes(*px);
    *px = ((dst & keep) | (src & !keep)).to_le_bytes();
}

/// Writes one packed RGBA8 pixel through a precomputed keep mask into a byte plane.
#[inline(always)]
fn write_rgba8_px_masked(bytes: &mut [u8], idx: usize, px: [u8; 4], keep: u32) {
    let base = idx * 4;
    if let Some(dst) = bytes.get_mut(base..base + 4) {
        let cur = [dst[0], dst[1], dst[2], dst[3]];
        let out =
            ((u32::from_le_bytes(cur) & keep) | (u32::from_le_bytes(px) & !keep)).to_le_bytes();
        dst.copy_from_slice(&out);
    }
}

/// Partial-mask or out-of-bounds `gl_FragDepth` target quad, outlined so the full-quad
/// SIMD flush keeps one compact frame.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_frag_depth_target_quad_general<const LEQUAL: bool>(
    batch: &Batch,
    alive_bits: u32,
    q: usize,
    depth_buf: &mut [f32],
    bytes: &mut [u8],
    width: usize,
    write_depth: bool,
    full_mask: bool,
    keep: u32,
    alpha_or: u32,
) {
    let ql = q & QUAD_MASK;
    let m = (alive_bits >> (ql * 4)) & 0xF;
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let px0u = px0 as usize;
    let row0 = (py0 as usize) * width;
    let row1 = row0 + width;
    let base = row0 + px0u;
    let (i0, i1, i2, i3) = if m == 0xF {
        (base, base + 1, row1 + px0u, row1 + px0u + 1)
    } else {
        (
            if m & 1 != 0 { base } else { 0 },
            if m & 2 != 0 { base + 1 } else { 0 },
            if m & 4 != 0 { row1 + px0u } else { 0 },
            if m & 8 != 0 { row1 + px0u + 1 } else { 0 },
        )
    };
    let cur = Lane4::from_f32s(depth_buf[i0], depth_buf[i1], depth_buf[i2], depth_buf[i3]);
    let zs = sanitize_depth_lane(batch.depth[ql]);
    let written = frag_depth_quad(batch, ql);
    let z = resolve_frag_depth_lane(written, zs);
    let cmp = if LEQUAL { z.le(cur) } else { z.lt(cur) };
    let pass = m & cmp.bitmask();
    if pass == 0 {
        return;
    }
    let idxs = [i0, i1, i2, i3];
    if write_depth {
        let zf = z.to_f32s();
        if pass == 0xF {
            if let Some(dst) = depth_buf.get_mut(i0..i0 + 2) {
                dst.copy_from_slice(&zf[0..2]);
            } else {
                depth_buf[i0] = zf[0];
                depth_buf[i1] = zf[1];
            }
            if let Some(dst) = depth_buf.get_mut(i2..i2 + 2) {
                dst.copy_from_slice(&zf[2..4]);
            } else {
                depth_buf[i2] = zf[2];
                depth_buf[i3] = zf[3];
            }
        } else {
            let mut dm = pass;
            while dm != 0 {
                let li = dm.trailing_zeros() as usize;
                dm &= dm - 1;
                depth_buf[idxs[li & 3]] = zf[li & 3];
            }
        }
    }
    let w = pack_rgba8_quad_or_words(
        batch.outs[0][0].0[ql],
        batch.outs[0][1].0[ql],
        batch.outs[0][2].0[ql],
        batch.outs[0][3].0[ql],
        alpha_or,
    );
    if full_mask {
        if pass == 0xF {
            let top = (u64::from(w[1]) << 32) | u64::from(w[0]);
            let bot = (u64::from(w[3]) << 32) | u64::from(w[2]);
            let base0 = i0 * 4;
            if let Some(dst) = bytes.get_mut(base0..base0 + 8) {
                dst.copy_from_slice(&top.to_le_bytes());
            } else {
                for li in 0..2 {
                    let base = idxs[li] * 4;
                    if let Some(dst) = bytes.get_mut(base..base + 4) {
                        dst.copy_from_slice(&w[li].to_le_bytes());
                    }
                }
            }
            let base2 = i2 * 4;
            if let Some(dst) = bytes.get_mut(base2..base2 + 8) {
                dst.copy_from_slice(&bot.to_le_bytes());
            } else {
                for li in 2..4 {
                    let base = idxs[li] * 4;
                    if let Some(dst) = bytes.get_mut(base..base + 4) {
                        dst.copy_from_slice(&w[li].to_le_bytes());
                    }
                }
            }
        } else {
            let mut cm = pass;
            while cm != 0 {
                let li = cm.trailing_zeros() as usize;
                cm &= cm - 1;
                let base = idxs[li & 3] * 4;
                if let Some(dst) = bytes.get_mut(base..base + 4) {
                    dst.copy_from_slice(&w[li & 3].to_le_bytes());
                }
            }
        }
    } else {
        let mut cm = pass;
        while cm != 0 {
            let li = cm.trailing_zeros() as usize;
            cm &= cm - 1;
            let px_word = w[li & 3].to_le_bytes();
            write_rgba8_px_masked(bytes, idxs[li & 3], px_word, keep);
        }
    }
}

fn frag_depth_target_general_less(
    batch: &Batch,
    alive_bits: u32,
    q: usize,
    depth_buf: &mut [f32],
    bytes: &mut [u8],
    width: usize,
    write_depth: bool,
    full_mask: bool,
    keep: u32,
    alpha_or: u32,
) {
    flush_frag_depth_target_quad_general::<false>(
        batch,
        alive_bits,
        q,
        depth_buf,
        bytes,
        width,
        write_depth,
        full_mask,
        keep,
        alpha_or,
    );
}

fn frag_depth_target_general_lequal(
    batch: &Batch,
    alive_bits: u32,
    q: usize,
    depth_buf: &mut [f32],
    bytes: &mut [u8],
    width: usize,
    write_depth: bool,
    full_mask: bool,
    keep: u32,
    alpha_or: u32,
) {
    flush_frag_depth_target_quad_general::<true>(
        batch,
        alive_bits,
        q,
        depth_buf,
        bytes,
        width,
        write_depth,
        full_mask,
        keep,
        alpha_or,
    );
}

type FragDepthGeneralFn = for<'a, 'b, 'c> fn(
    &'a Batch,
    u32,
    usize,
    &'b mut [f32],
    &'c mut [u8],
    usize,
    bool,
    bool,
    u32,
    u32,
);

/// `0` = `LESS`, `1` = `LEQUAL` partial-quad fallback.
const FRAG_DEPTH_GENERAL: [FragDepthGeneralFn; 2] = [
    frag_depth_target_general_less,
    frag_depth_target_general_lequal,
];

/// Cold cached blend commit: builds the scalar RGBA arrays out of the caller's frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cache_blend_pixel(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    let force = ctx.force_opaque_alpha;
    let dst = cache_read_rgba(cache, idx);
    let out = force_alpha(blend_rgba([r, g, b, a], dst, &ctx.state.blend), force);
    let mask = force_alpha_mask(ctx.state.color_mask, force);
    cache_write_rgba(cache, idx, out, mask);
}

/// Cold masked cached color commit: builds the scalar RGBA array out of the caller's frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cache_write_masked(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    let force = ctx.force_opaque_alpha;
    let mask = force_alpha_mask(ctx.state.color_mask, force);
    cache_write_rgba(cache, idx, force_alpha([r, g, b, a], force), mask);
}

/// Tile-cache variant of `write_pixel`; the cache only holds draw buffer 0.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_pixel_cache(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    depth: f32,
    front: bool,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    color_count: usize,
) {
    cache_commit_planes(ctx, cache, idx, depth, front);
    if color_count == 0 || ctx.state.draw_buffers[0] != Some(0) {
        return;
    }
    if ctx.state.blend.enabled {
        cache_blend_pixel(ctx, cache, idx, r, g, b, a);
    } else if ctx.state.color_mask == [true; 4] {
        let mut px = pack_u8x4_scalar(r, g, b, a);
        if ctx.force_opaque_alpha {
            px[3] = 255;
        }
        cache.color[idx & TILE_MASK] = px;
        cache.mark_color(idx);
    } else {
        cache_write_masked(ctx, cache, idx, r, g, b, a);
    }
}

/// Path B commit: writes pre-packed bytes when blending and masking are inactive.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_pixel_cache_fast(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    depth: f32,
    front: bool,
    color: [f32; 4],
    packed: [u8; 4],
    color_count: usize,
) {
    cache_commit_planes(ctx, cache, idx, depth, front);
    if color_count == 0 || ctx.state.draw_buffers[0] != Some(0) {
        return;
    }
    if !ctx.state.blend.enabled && ctx.state.color_mask == [true; 4] {
        cache.color[idx & TILE_MASK] = packed;
        cache.mark_color(idx);
    } else {
        let force = ctx.force_opaque_alpha;
        let dst = cache_read_rgba(cache, idx);
        let out = force_alpha(blend_rgba(color, dst, &ctx.state.blend), force);
        let mask = force_alpha_mask(ctx.state.color_mask, force);
        cache_write_rgba(cache, idx, out, mask);
    }
}

/// Loads the requested tile-local color rows from the clean clear value or color plane.
fn load_color_rows(
    cache: &mut TileCache,
    target: &RenderTarget,
    tile: Rect,
    mut missing: u32,
) -> usize {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let width = target.width as usize;
    // Only a tile aligned to the 32x32 grid maps to one clean bit; any offset stays a load.
    let grid_aligned = (tile.x & (TILE_SIZE - 1)) == 0 && (tile.y & (TILE_SIZE - 1)) == 0;
    let gx = (tile.x / TILE_SIZE) as usize;
    let gy = (tile.y / TILE_SIZE) as usize;
    let clean = grid_aligned && target.is_color0_tile_clean(gx, gy);
    let clear = if clean {
        target.clear_color0_val()
    } else {
        [0; 4]
    };
    let plane = match target.colors[0].as_ref() {
        Some(ColorPlane::Rgba8(plane)) if !clean => Some(plane),
        _ => None,
    };
    let mut loaded = 0usize;
    while missing != 0 {
        let r = missing.trailing_zeros() as usize;
        missing &= missing - 1;
        let dst = r * TILE_STRIDE;
        if clean {
            if let Some(row) = cache.color.get_mut(dst..dst + tw) {
                row.fill(clear);
            }
        } else if let Some(plane) = plane {
            let src = ((tile.y as usize + r) * width + tile.x as usize) * 4;
            if let (Some(row), Some(src_row)) = (
                cache.color.get_mut(dst..dst + tw),
                plane.get(src..src + tw * 4),
            ) {
                row.as_flattened_mut().copy_from_slice(src_row);
            }
        }
        cache.loaded_color |= 1u32 << r;
        loaded += 1;
    }
    loaded
}

/// Loads the active planes of one tile into the L1 cache, row by row.
#[allow(clippy::too_many_arguments)]
fn load_tile(
    cache: &mut TileCache,
    target: &mut RenderTarget,
    tile: Rect,
    ctx: &DrawCtx,
    row_min: i32,
    row_max: i32,
    bin_len: usize,
    persistent: bool,
) {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let width = target.width as usize;
    let plan = ctx.cache;
    // Clamp the touched rows to the tile; `get` below then skips a row instead of trapping.
    let rows = row_min.clamp(0, TILE_SIZE) as usize..row_max.clamp(0, TILE_SIZE) as usize;
    let (row_lo, row_hi) = (rows.start, rows.end);
    // Only a tile aligned to the 32x32 grid maps to one clean bit; any offset stays a load.
    let grid_aligned = (tile.x & (TILE_SIZE - 1)) == 0 && (tile.y & (TILE_SIZE - 1)) == 0;
    let gx = (tile.x / TILE_SIZE) as usize;
    let gy = (tile.y / TILE_SIZE) as usize;
    cache.loaded_color = 0;
    if plan.color && !plan.depth_load {
        if grid_aligned && target.is_color0_tile_clean(gx, gy) {
            let value = target.clear_color0_val();
            if tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                if let Some(span) = cache.color.get_mut(start..end) {
                    span.fill(value);
                }
            } else {
                for r in rows.clone() {
                    let dst = r * TILE_STRIDE;
                    if let Some(row) = cache.color.get_mut(dst..dst + tw) {
                        row.fill(value);
                    }
                }
            }
        } else if let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_ref() {
            for r in rows.clone() {
                let src = ((tile.y as usize + r) * width + tile.x as usize) * 4;
                let dst = r * TILE_STRIDE;
                // A valid tile always fits, so the row copy is unchanged; `get` avoids a trap.
                let (Some(row), Some(src_row)) = (
                    cache.color.get_mut(dst..dst + tw),
                    plane.get(src..src + tw * 4),
                ) else {
                    continue;
                };
                row.as_flattened_mut().copy_from_slice(src_row);
            }
        }
        cache.loaded_color = u32::MAX;
    }
    if plan.depth_load {
        // Hi-Z is only sound while depth can only decrease, i.e. `LESS`/`LEQUAL`.
        let depth_func_ok = matches!(
            ctx.state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal
        );
        let clean_aligned = grid_aligned && target.is_depth_tile_clean(gx, gy);
        // A deferred plane holds stale bytes outside its still-clean tiles, so a tile that
        // will be read or stored first gets its clear value back in the backing plane.
        if target.is_depth_deferred() && (plan.depth_store || !clean_aligned) {
            target.materialize_depth_rect(tile);
        }
        if clean_aligned {
            let value = target.clear_depth_val();
            if tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                if let Some(span) = cache.depth.get_mut(start..end) {
                    span.fill(value);
                }
            } else {
                for r in rows.clone() {
                    let dst = r * TILE_STRIDE;
                    if let Some(row) = cache.depth.get_mut(dst..dst + tw) {
                        row.fill(value);
                    }
                }
            }
            // Every scanned row of a clean tile holds `value`, so the bound is exact.
            cache.hiz_max.fill(value);
            cache.hiz_valid = depth_func_ok;
            cache.hiz_full = depth_func_ok;
            cache.depth_clean = true;
        } else if let Some(plane) = target.depth.as_ref() {
            cache.depth_clean = false;
            for r in rows.clone() {
                let src = (tile.y as usize + r) * width + tile.x as usize;
                let dst = r * TILE_STRIDE;
                let (Some(row), Some(src_row)) =
                    (cache.depth.get_mut(dst..dst + tw), plane.get(src..src + tw))
                else {
                    continue;
                };
                row.copy_from_slice(src_row);
            }
            // A persisted whole-tile bound replaces the 1 KB scan; otherwise only a busy bin
            // pays for it, and only block-aligned rows make the scan whole-tile valid.
            let persisted = if persistent && grid_aligned {
                target.tile_hiz_max(gx, gy)
            } else {
                None
            };
            if let Some(hiz) = persisted {
                cache.hiz_max = hiz;
                cache.hiz_valid = depth_func_ok;
                cache.hiz_full = depth_func_ok;
            } else if depth_func_ok && bin_len >= 4 {
                cache.hiz_full = row_lo % 8 == 0 && row_hi % 8 == 0;
                cache.hiz_valid = compute_hiz(cache, row_lo, row_hi);
                cache.hiz_full &= cache.hiz_valid;
            } else {
                cache.hiz_valid = false;
                cache.hiz_full = false;
            }
        }
        #[cfg(test)]
        if cache.corrupt_hiz {
            cache.hiz_max = [0.0; 16];
        }
    }
    if plan.stencil_load {
        let clean_aligned = grid_aligned && target.is_stencil_tile_clean(gx, gy);
        if target.is_stencil_deferred() && (plan.stencil_store || !clean_aligned) {
            target.materialize_stencil_rect(tile);
        }
        if clean_aligned {
            let value = target.clear_stencil_val();
            if tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                if let Some(span) = cache.stencil.get_mut(start..end) {
                    span.fill(value);
                }
            } else {
                for r in rows {
                    let dst = r * TILE_STRIDE;
                    if let Some(row) = cache.stencil.get_mut(dst..dst + tw) {
                        row.fill(value);
                    }
                }
            }
        } else if let Some(plane) = target.stencil.as_ref() {
            for r in rows {
                let src = (tile.y as usize + r) * width + tile.x as usize;
                let dst = r * TILE_STRIDE;
                let (Some(row), Some(src_row)) = (
                    cache.stencil.get_mut(dst..dst + tw),
                    plane.get(src..src + tw),
                ) else {
                    continue;
                };
                row.copy_from_slice(src_row);
            }
        }
    }
}

/// Recomputes the per-8x8 `max_z` bound from the depth rows this draw loaded.
/// Blocks with no loaded row get `1.0`, which can never reject a `[0, 1]` triangle.
fn compute_hiz(cache: &mut TileCache, row_lo: usize, row_hi: usize) -> bool {
    if row_lo >= row_hi {
        return false;
    }
    for by in 0..4usize {
        let r0 = (by * 8).max(row_lo);
        let r1 = ((by * 8 + 8).min(row_hi)).max(r0);
        for bx in 0..4usize {
            let idx = (by << 2) | bx;
            if r0 >= r1 {
                cache.hiz_max[idx] = 1.0;
                continue;
            }
            let mut acc = Lane4::splat_f32(f32::NEG_INFINITY);
            for r in r0..r1 {
                let base = (r * TILE_STRIDE + bx * 8) & (TILE_PIXELS - 8);
                let lo = Lane4::from_f32s(
                    cache.depth[base],
                    cache.depth[base + 1],
                    cache.depth[base + 2],
                    cache.depth[base + 3],
                );
                let hi = Lane4::from_f32s(
                    cache.depth[base + 4],
                    cache.depth[base + 5],
                    cache.depth[base + 6],
                    cache.depth[base + 7],
                );
                acc = acc.max(lo).max(hi);
            }
            let v = acc.to_f32s();
            let max = v[0].max(v[1]).max(v[2]).max(v[3]);
            cache.hiz_max[idx] = if max.is_finite() { max } else { 1.0 };
        }
    }
    true
}

/// Tile-local 8x8 block index of the 2x2 quad whose top-left pixel is `(qx, qy)`.
#[inline(always)]
fn hiz_block(qx: i32, qy: i32, tile: Rect) -> usize {
    hiz_block_local(qx - tile.x, qy - tile.y)
}

/// Tile-local 8x8 block index from already tile-local coordinates.
#[inline(always)]
fn hiz_block_local(lx: i32, ly: i32) -> usize {
    let lx = lx.clamp(0, TILE_SIZE - 1);
    let ly = ly.clamp(0, TILE_SIZE - 1);
    (((ly >> 3) << 2) | (lx >> 3)) as usize
}

/// Records the pixels of a 2x2 sub-quad a coarse-VRS flush wrote, with the depth it stored.
/// A sub-quad on a block boundary spans two blocks, but its pixels are still block-local.
/// A full in-tile quad whose pixels share one 8x8 block is the common case and updates that
/// block with one read-modify-write instead of four per-pixel iterations.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn note_block_quad(
    written: &mut [u64; 16],
    written_z: &mut [f32; 16],
    qx: i32,
    qy: i32,
    tile_x: i32,
    tile_y: i32,
    z0: f32,
    z1: f32,
    z2: f32,
    z3: f32,
    non_finite: u32,
    m: u32,
) -> bool {
    if m == 0xF {
        let lx = qx - tile_x;
        let ly = qy - tile_y;
        if (lx as u32) < (TILE_SIZE - 1) as u32 && (ly as u32) < (TILE_SIZE - 1) as u32 {
            let cx = lx & 7;
            let cy = ly & 7;
            if cx < 7 && cy < 7 {
                let b = (((ly >> 3) << 2) | (lx >> 3)) as usize & 15;
                let bit = (cy * 8 + cx) as u32;
                written[b] |= (0b11u64 << bit) | (0b11u64 << (bit + 8));
                if non_finite & m != 0 {
                    // Stored as 1.0, which can exceed the inherited bound; force a taint.
                    written_z[b] = f32::INFINITY;
                    return true;
                }
                let mut zmax = z0;
                if z1 > zmax {
                    zmax = z1;
                }
                if z2 > zmax {
                    zmax = z2;
                }
                if z3 > zmax {
                    zmax = z3;
                }
                if zmax > written_z[b] {
                    written_z[b] = zmax;
                }
                return false;
            }
        }
    }
    note_block_quad_slow(
        written, written_z, qx, qy, tile_x, tile_y, z0, z1, z2, z3, non_finite, m,
    )
}

/// Partial-coverage or block-boundary branch of `note_block_quad`, outlined from the VRS loop.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn note_block_quad_slow(
    written: &mut [u64; 16],
    written_z: &mut [f32; 16],
    qx: i32,
    qy: i32,
    tile_x: i32,
    tile_y: i32,
    z0: f32,
    z1: f32,
    z2: f32,
    z3: f32,
    non_finite: u32,
    m: u32,
) -> bool {
    let mut tainted = false;
    for i in 0..4 {
        if m & (1 << i) == 0 {
            continue;
        }
        let z = match i {
            0 => z0,
            1 => z1,
            2 => z2,
            _ => z3,
        };
        let lx = qx + (i & 1) - tile_x;
        let ly = qy + (i >> 1) - tile_y;
        if lx < 0 || ly < 0 || lx >= TILE_SIZE || ly >= TILE_SIZE {
            continue;
        }
        let b = (((ly >> 3) << 2) | (lx >> 3)) as usize & 15;
        let bit = ((ly & 7) * 8 + (lx & 7)) as u32;
        written[b] |= 1u64 << bit;
        if non_finite & (1 << i) != 0 {
            // Stored as 1.0, which can exceed the inherited bound; force a taint.
            written_z[b] = f32::INFINITY;
            tainted = true;
            continue;
        }
        // The bound must cover the depth the flush actually stored, not the raw interpolation.
        if z > written_z[b] {
            written_z[b] = z;
        }
    }
    tainted
}

/// Stencil and partial-coverage branch of the solid fill path, outlined from the hot loop.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn solid_or_stencil_quad_slow(
    cache: &mut TileCache,
    state: &DrawState,
    front: bool,
    qx: i32,
    qy: i32,
    tile: Rect,
    cov_bits: u32,
    packed: Option<[u8; 4]>,
    write_color: bool,
    stencil_on: bool,
    zless: &mut ZlessTri,
) {
    // Store through the caller's early-Z struct so the optimizer treats this call as
    // modifying it and reloads the per-triangle vectors instead of spilling them.
    zless.sink = qx as u32;
    let face = stencil_face(state, front);
    let func = face.func;
    let ref_val = face.ref_val;
    let read_mask = face.read_mask;
    let write_mask = face.write_mask;
    let fail = face.fail;
    let zpass = face.zpass;
    let ref_masked = ref_val & read_mask;
    let mut dirty_stencil = 0u32;
    let mut dirty_color = 0u32;
    let mut m = cov_bits;
    while m != 0 {
        let i = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = qx + (i as i32 & 1);
        let py = qy + (i as i32 >> 1);
        let idx = ((py - tile.y) as usize * TILE_STRIDE + (px - tile.x) as usize) & TILE_MASK;
        if stencil_on {
            let cur = cache.stencil[idx];
            let pass = func.test_u8(ref_masked, cur & read_mask);
            let op = if pass { zpass } else { fail };
            let next = op.apply(cur, ref_val);
            cache.stencil[idx] = (cur & !write_mask) | (next & write_mask);
            dirty_stencil |= row_mask(idx);
            if !pass {
                continue;
            }
        }
        if write_color {
            if let Some(packed) = packed {
                cache.color[idx] = packed;
                dirty_color |= row_mask(idx);
            }
        }
    }
    cache.dirty_stencil |= dirty_stencil;
    cache.dirty_color |= dirty_color;
}

/// Fills one clipped row segment with a constant color and depth in the tile cache.
#[inline(never)]
fn fill_color_depth_span(
    cache: &mut TileCache,
    base: usize,
    lx0: usize,
    lx1: usize,
    px: [u8; 4],
    z: f32,
) {
    if let Some(span) = cache.color.get_mut(base + lx0..base + lx1) {
        span.fill(px);
    }
    if let Some(span) = cache.depth.get_mut(base + lx0..base + lx1) {
        span.fill(z);
    }
}

/// True when scalar span math cannot overflow or produce NaN for this triangle.
fn const_span_safe(tri: &PreparedTri) -> bool {
    const LIMIT: f32 = 1.0e6;
    let edges = tri.edges();
    edges.iter().all(|edge| {
        edge.a.is_finite()
            && edge.b.is_finite()
            && edge.c.is_finite()
            && edge.a.abs() <= LIMIT
            && edge.b.abs() <= LIMIT
            && edge.c.abs() <= LIMIT
    }) && tri.z.iter().all(|z| z.is_finite() && z.abs() <= LIMIT)
        && tri.depth_bias.is_finite()
        && tri.depth_bias.abs() <= LIMIT
        && tri.inv_area.is_finite()
        && tri.inv_area.abs() <= LIMIT
}

/// Narrows `[lo, hi)` by edge `edge` and returns the packed `(lo << 32) | hi`.
#[inline(never)]
fn clip_edge_pos(tri: &PreparedTri, edge: usize, lo: i32, hi: i32, py: i32) -> u64 {
    let (p, q) = match edge {
        0 => (tri.pos[0], tri.pos[1]),
        1 => (tri.pos[1], tri.pos[2]),
        _ => (tri.pos[2], tri.pos[0]),
    };
    let (p0, p1, q0, q1) = (p[0], p[1], q[0], q[1]);
    let a = p1 - q1;
    let b = q0 - p0;
    let c = p0 * q1 - q0 * p1;
    let y = py as f32 + 0.5;
    let product = y * b;
    let ey = product + c;
    let top_left = (p1 == q1 && q0 < p0) || (q1 < p1);
    let threshold = if top_left { 0.0 } else { f32::from_bits(1) };
    clip_edge_interval(lo, hi, a, ey, threshold)
}

/// Edge value at sample column `x` for one edge from its two screen vertices.
#[inline(always)]
fn edge_pos_at(x: i32, p: [f32; 2], q: [f32; 2], y: f32) -> f32 {
    let a = p[1] - q[1];
    let b = q[0] - p[0];
    let c = p[0] * q[1] - q[0] * p[1];
    let product = y * b;
    let ey = product + c;
    edge_at(x, a, ey)
}

/// Early-Z pass mask of one constant-depth row; high 32 bits hold skipped block count.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn const_z_row_pass<const LEQUAL: bool>(
    cache: &TileCache,
    tile: Rect,
    lo: i32,
    hi: i32,
    py: i32,
    z: f32,
    skip_blocks: u16,
) -> u64 {
    let ly = py - tile.y;
    let by = (ly >> 3) as u32;
    let bx0 = ((lo - tile.x) >> 3) as u32;
    let bx1 = ((hi - 1 - tile.x) >> 3) as u32;
    let base = ly as usize * TILE_STRIDE;
    let mut row_pass = 0u32;
    let mut skipped = 0u32;
    for bx in bx0..=bx1 {
        let b = ((by << 2) | bx) as usize & 15;
        if skip_blocks != 0 && skip_blocks & (1 << b) != 0 {
            skipped += 1;
            continue;
        }
        let block_x0 = tile.x + (bx as i32) * 8;
        let seg_lo = lo.max(block_x0);
        let seg_hi = hi.min(block_x0 + 8);
        let col0 = (seg_lo - block_x0) as usize;
        let col1 = (seg_hi - block_x0) as usize;
        let block_col = (block_x0 - tile.x) as usize;
        let mut c = 0usize;
        while c < 8 {
            if c >= col0 && c < col1 {
                let lx = block_col + c;
                let cur = cache.depth[(base + lx) & TILE_MASK];
                let pass = if LEQUAL { z <= cur } else { z < cur };
                if pass {
                    row_pass |= 1u32 << (lx & 31);
                }
            }
            c += 1;
        }
    }
    row_pass as u64 | ((skipped as u64) << 32)
}

/// Clamped interpolated depth of one pixel, matching `interp_depth_lane` and its clamp.
#[inline(never)]
fn const_sloped_z(tri: &PreparedTri, x: i32, py: i32) -> f32 {
    let p0 = tri.pos[0];
    let p1 = tri.pos[1];
    let p2 = tri.pos[2];
    let y = py as f32 + 0.5;
    let e0 = edge_pos_at(x, p0, p1, y);
    let e2 = edge_pos_at(x, p2, p0, y);
    let inv_area = tri.inv_area;
    let w2 = e0 * inv_area;
    let w1 = e2 * inv_area;
    let z0 = tri.z[0];
    let dz1 = tri.z[1] - z0;
    let dz2 = tri.z[2] - z0;
    let mut z = z0 + w1 * dz1;
    z = z + w2 * dz2;
    let bias = tri.depth_bias;
    if bias != 0.0 {
        z = z + bias;
    }
    z.max(0.0).min(1.0)
}

/// Edge value at sample column `x`, in the same order as the Lane4 edge evaluation.
#[inline(always)]
fn edge_at(x: i32, a: f32, ey: f32) -> f32 {
    let sx = x as f32 + 0.5;
    let product = sx * a;
    product + ey
}

/// True when one edge accepts the sample at column `x`.
#[inline(always)]
fn edge_hit(x: i32, a: f32, ey: f32, threshold: f32) -> bool {
    edge_at(x, a, ey) >= threshold
}

/// Narrows `[lo, hi)` to the columns one edge accepts; `a` is monotone in `x`.
#[inline(never)]
fn clip_edge_interval(lo: i32, hi: i32, a: f32, ey: f32, threshold: f32) -> u64 {
    let mut out_lo = lo;
    let mut out_hi = hi;
    if out_lo < out_hi {
        if a > 0.0 {
            if !edge_hit(out_hi - 1, a, ey, threshold) {
                out_lo = out_hi;
            } else if !edge_hit(out_lo, a, ey, threshold) {
                let mut l = out_lo;
                let mut r = out_hi;
                while l < r {
                    let m = l + ((r - l) >> 1);
                    if edge_hit(m, a, ey, threshold) {
                        r = m;
                    } else {
                        l = m + 1;
                    }
                }
                out_lo = l;
            }
        } else if a < 0.0 {
            if !edge_hit(out_lo, a, ey, threshold) {
                out_lo = out_hi;
            } else if !edge_hit(out_hi - 1, a, ey, threshold) {
                let mut l = out_lo;
                let mut r = out_hi;
                while l < r {
                    let m = l + ((r - l) >> 1);
                    if edge_hit(m, a, ey, threshold) {
                        l = m + 1;
                    } else {
                        r = m;
                    }
                }
                out_hi = l;
            }
        } else if !edge_hit(out_lo, a, ey, threshold) {
            out_lo = out_hi;
        }
    }
    ((out_lo as u32 as u64) << 32) | out_hi as u32 as u64
}

/// True when a triangle whose minimum depth is `min_z` cannot pass against `max_z`.
/// `LESS` needs strictness because equal depth fails; `LEQUAL` accepts it.
#[inline(always)]
fn hiz_rejects(min_z: f32, max_z: f32, lequal: bool) -> bool {
    if lequal {
        min_z > max_z
    } else {
        min_z >= max_z
    }
}

/// Writes back only the rows each plane actually modified, returning the row count stored.
fn store_tile(
    cache: &TileCache,
    target: &mut RenderTarget,
    tile: Rect,
    ctx: &DrawCtx,
    row_min: i32,
    row_max: i32,
) -> usize {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let width = target.width as usize;
    let row_bytes = width * 4;
    let x_byte = tile.x as usize * 4;
    let copy_bytes = tw * 4;
    let plan = ctx.cache;
    let lo = row_min.clamp(0, TILE_SIZE) as usize;
    let hi = row_max.clamp(0, TILE_SIZE) as usize;
    if lo >= hi {
        return 0;
    }
    // The dirty bits already sit inside this span; intersecting keeps a stray bit honest.
    let span = if hi >= TILE_SIZE as usize {
        !0u32 << lo
    } else {
        (!0u32 << lo) & (!0u32 >> (32 - hi))
    };
    let mut written = 0usize;
    let mut color_stored = false;
    let mut depth_stored = false;
    let mut stencil_stored = false;
    if plan.color {
        let mut bits = cache.dirty_color & span;
        if bits != 0 {
            if let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_mut() {
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let dst = (tile.y as usize + r) * row_bytes + x_byte;
                    let src = r * TILE_STRIDE;
                    let (Some(row), Some(dst_row)) = (
                        cache.color.get(src..src + tw),
                        plane.get_mut(dst..dst + copy_bytes),
                    ) else {
                        continue;
                    };
                    dst_row.copy_from_slice(row.as_flattened());
                    written += 1;
                    color_stored = true;
                }
            }
        }
    }
    if plan.depth_store {
        let mut bits = cache.dirty_depth & span;
        if bits != 0 {
            if let Some(plane) = target.depth.as_mut() {
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let dst = (tile.y as usize + r) * width + tile.x as usize;
                    let src = r * TILE_STRIDE;
                    let (Some(row), Some(dst_row)) =
                        (cache.depth.get(src..src + tw), plane.get_mut(dst..dst + tw))
                    else {
                        continue;
                    };
                    dst_row.copy_from_slice(row);
                    written += 1;
                    depth_stored = true;
                }
            }
        }
    }
    if plan.stencil_store {
        let mut bits = cache.dirty_stencil & span;
        if bits != 0 {
            if let Some(plane) = target.stencil.as_mut() {
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let dst = (tile.y as usize + r) * width + tile.x as usize;
                    let src = r * TILE_STRIDE;
                    let (Some(row), Some(dst_row)) = (
                        cache.stencil.get(src..src + tw),
                        plane.get_mut(dst..dst + tw),
                    ) else {
                        continue;
                    };
                    dst_row.copy_from_slice(row);
                    written += 1;
                    stencil_stored = true;
                }
            }
        }
    }
    let rect = Rect {
        x: tile.x,
        y: tile.y + lo as i32,
        w: tw as i32,
        h: (hi - lo) as i32,
    };
    if color_stored {
        target.mark_color0_dirty(rect);
    }
    if depth_stored {
        target.mark_depth_dirty(rect);
    }
    if stencil_stored {
        target.mark_stencil_dirty(rect);
    }
    written
}

/// Per-nibble lane masks: `NIBBLE_MASKS[n][i]` is all-ones when bit `i` of `n` is set.
const NIBBLE_MASKS: [[u32; 4]; 16] = [
    [0, 0, 0, 0],
    [!0, 0, 0, 0],
    [0, !0, 0, 0],
    [!0, !0, 0, 0],
    [0, 0, !0, 0],
    [!0, 0, !0, 0],
    [0, !0, !0, 0],
    [!0, !0, !0, 0],
    [0, 0, 0, !0],
    [!0, 0, 0, !0],
    [0, !0, 0, !0],
    [!0, !0, 0, !0],
    [0, 0, !0, !0],
    [!0, 0, !0, !0],
    [0, !0, !0, !0],
    [!0, !0, !0, !0],
];

/// Builds a 16-lane mask from a bitmask where bit `n` is lane `n`.
fn mask16(bits: u32) -> Lane16 {
    Lane16(core::array::from_fn(|q| {
        Lane4::from_bits(NIBBLE_MASKS[((bits >> (q * 4)) & 0xF) as usize])
    }))
}

/// Converts a 16-lane `Lane16` survivor mask into a 16-bit bitmask gated by `cov`.
fn alive_bitmask(cov: u32, alive: Lane16) -> u32 {
    let bits = alive.0[0].bitmask()
        | (alive.0[1].bitmask() << 4)
        | (alive.0[2].bitmask() << 8)
        | (alive.0[3].bitmask() << 12);
    cov & bits
}

/// Grows `vec` to `need` elements without letting its capacity pass `cap`.
fn reserve_within<T>(vec: &mut Vec<T>, need: usize, cap: usize) -> bool {
    if need > cap {
        return false;
    }
    if need <= vec.capacity() {
        return true;
    }
    let target = vec.capacity().saturating_mul(2).max(need).min(cap);
    vec.try_reserve_exact(target - vec.len()).is_ok()
}

/// Maps an `f32` to a `u32` whose unsigned order matches `f32::total_cmp`.
#[inline]
fn f32_sort_key(v: f32) -> u32 {
    let b = v.to_bits();
    let mask = if (b as i32) < 0 {
        u32::MAX
    } else {
        0x8000_0000
    };
    b ^ mask
}

/// Counts one 8-bit digit slice of the packed sort keys into `counts`.
fn radix_histogram(src: &[u64], counts: &mut [u32], shift: u32) {
    for &e in src {
        let digit = (((e >> 32) as u32) >> shift) & 0xFF;
        if let Some(slot) = counts.get_mut(digit as usize) {
            *slot += 1;
        }
    }
}

/// Scatters packed sort keys into `to` by one 8-bit digit slice using `counts` cursors.
fn radix_scatter(from: &[u64], to: &mut [u64], counts: &mut [u32], shift: u32) {
    for &e in from {
        let digit = (((e >> 32) as u32) >> shift) & 0xFF;
        if let Some(slot) = counts.get_mut(digit as usize) {
            let at = *slot as usize;
            *slot += 1;
            if let Some(dst) = to.get_mut(at) {
                *dst = e;
            }
        }
    }
}

/// Adds one to the bin count of every tile in `[tx0, tx1] x [ty0, ty1]`.
#[inline(never)]
fn count_tri_bins(bin_counts: &mut [u32], tiles_x: i32, tx0: i32, ty0: i32, tx1: i32, ty1: i32) {
    let span = (tx1 - tx0 + 1) as usize;
    for ty in ty0..=ty1 {
        let Ok(start) = usize::try_from(ty * tiles_x + tx0) else {
            continue;
        };
        let end = start.saturating_add(span).min(bin_counts.len());
        let Some(row) = bin_counts.get_mut(start..end) else {
            continue;
        };
        for count in row {
            *count += 1;
        }
    }
}

/// Scatters one triangle index into every tile bin in `[tx0, ty0, tx1, ty1]`.
fn scatter_tri_bins(
    bin_cursor: &mut [u32],
    bin_tris: &mut [u32],
    tiles_x: i32,
    tri: u32,
    [tx0, ty0, tx1, ty1]: [i32; 4],
) {
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let tile = ty * tiles_x + tx;
            if tile < 0 {
                continue;
            }
            let Some(slot) = bin_cursor.get_mut(tile as usize) else {
                continue;
            };
            let at = *slot as usize;
            if let Some(dst) = bin_tris.get_mut(at) {
                *dst = tri;
                *slot += 1;
            }
        }
    }
}

/// Turns triangle lists, strips, and fans into prepared screen-space triangles.
struct Binner<'a> {
    ctx: &'a DrawCtx<'a>,
    tris: &'a mut Vec<PreparedTri>,
    vary: &'a mut Vec<f32>,
    bin_counts: &'a mut [u32],
    tri_tiles: &'a mut Vec<[i32; 4]>,
    tiles_x: i32,
    max_scratch_bytes: usize,
    tris_cap: usize,
    vary_cap: usize,
    oom: bool,
}

/// Triangle that passed winding, culling, and screen-bounds checks, before varyings.
/// `tri.vary_base` is filled in by `commit`, once the arena offset is known.
struct PreparedPush {
    tri: PreparedTri,
    /// True when normalization swapped vertices 1 and 2 to make the area positive.
    swapped: bool,
}

impl Binner<'_> {
    /// Admits `add` more triangle/vary/tile elements, flagging `oom` when they do not fit.
    fn admit(&mut self, add_tris: usize, add_vary: usize, add_tiles: usize) -> bool {
        let tris = self.tris.len().checked_add(add_tris);
        let vary = self.vary.len().checked_add(add_vary);
        let tiles = self.tri_tiles.len().checked_add(add_tiles);
        let fits = match (tris, vary, tiles) {
            (Some(tris), Some(vary), Some(tiles)) => {
                tris <= self.tris_cap
                    && vary <= self.vary_cap
                    && tiles <= self.tris_cap
                    && matches!(
                        self.scratch_bytes(tris, vary, tiles),
                        Some(bytes) if bytes <= self.max_scratch_bytes
                    )
            }
            _ => false,
        };
        if !fits {
            self.oom = true;
        }
        fits
    }

    /// Estimated live scratch bytes at the given pass-2 lengths, or `None` on overflow.
    fn scratch_bytes(&self, tris: usize, vary: usize, tiles: usize) -> Option<usize> {
        let tris = tris.checked_mul(core::mem::size_of::<PreparedTri>() + SORT_BYTES_PER_TRI)?;
        let vary = vary.checked_mul(core::mem::size_of::<f32>())?;
        let tiles = tiles.checked_mul(core::mem::size_of::<[i32; 4]>())?;
        let counts = self
            .bin_counts
            .len()
            .checked_mul(core::mem::size_of::<u32>())?;
        tris.checked_add(vary)?
            .checked_add(tiles)?
            .checked_add(counts)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn emit_mode(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        scratch: &mut ClipScratch,
    ) {
        match mode {
            PrimitiveMode::Triangles => {
                for tri in vertices.chunks_exact(stride * 3) {
                    let (a, rest) = tri.split_at(stride);
                    let (b, c) = rest.split_at(stride);
                    self.emit_triangle(a, b, c, scratch);
                }
            }
            PrimitiveMode::TriangleStrip => {
                let count = vertices.len() / stride;
                for i in 0..count.saturating_sub(2) {
                    let a = &vertices[i * stride..(i + 1) * stride];
                    let b = &vertices[(i + 1) * stride..(i + 2) * stride];
                    let c = &vertices[(i + 2) * stride..(i + 3) * stride];
                    if i % 2 == 0 {
                        self.emit_triangle(a, b, c, scratch);
                    } else {
                        self.emit_triangle(b, a, c, scratch);
                    }
                }
            }
            PrimitiveMode::TriangleFan => {
                let count = vertices.len() / stride;
                for i in 1..count.saturating_sub(1) {
                    let a = &vertices[..stride];
                    let b = &vertices[i * stride..(i + 1) * stride];
                    let c = &vertices[(i + 1) * stride..(i + 2) * stride];
                    self.emit_triangle(a, b, c, scratch);
                }
            }
            _ => {}
        }
    }

    fn emit_triangle(&mut self, a: &[f32], b: &[f32], c: &[f32], scratch: &mut ClipScratch) {
        if self.oom {
            return;
        }
        // Both planes are one compare per vertex: `z + w` is the near plane and `z - w`
        // the far plane, so an in-frustum triangle pays three extra compares and nothing
        // else. Anything failing goes to the cold clipper below.
        let aw = a.get(3).copied().unwrap_or(0.0);
        let bw = b.get(3).copied().unwrap_or(0.0);
        let cw = c.get(3).copied().unwrap_or(0.0);
        let az = a.get(2).copied().unwrap_or(0.0);
        let bz = b.get(2).copied().unwrap_or(0.0);
        let cz = c.get(2).copied().unwrap_or(0.0);
        let unclipped = aw >= MIN_CLIP_W
            && bw >= MIN_CLIP_W
            && cw >= MIN_CLIP_W
            && az + aw >= 0.0
            && bz + bw >= 0.0
            && cz + cw >= 0.0
            && az <= aw
            && bz <= bw
            && cz <= cw;
        if unclipped {
            self.emit_unclipped(a, b, c);
        } else {
            self.emit_clipped_triangle(a, b, c, scratch);
        }
    }

    /// Hot path: the triangle is fully in front of the near plane, so it needs no clipping.
    #[inline(never)]
    fn emit_unclipped(&mut self, a: &[f32], b: &[f32], c: &[f32]) {
        let ctx = self.ctx;
        let (Some(ac), Some(bc), Some(cc)) = (
            a.get(..4).and_then(|s| s.try_into().ok()),
            b.get(..4).and_then(|s| s.try_into().ok()),
            c.get(..4).and_then(|s| s.try_into().ok()),
        ) else {
            return;
        };
        let (Some((pa, za, iwa)), Some((pb, zb, iwb)), Some((pc, zc, iwc))) = (
            project_clip(ac, ctx.state, ctx.height),
            project_clip(bc, ctx.state, ctx.height),
            project_clip(cc, ctx.state, ctx.height),
        ) else {
            return;
        };
        let proj = [
            [pa[0], pa[1], za, iwa],
            [pb[0], pb[1], zb, iwb],
            [pc[0], pc[1], zc, iwc],
        ];
        let Some(prepared) = self.prepare(&proj[0], &proj[1], &proj[2], true) else {
            return;
        };
        let slots = ctx.vary_stride;
        let Some(add_vary) = slots.checked_mul(3) else {
            self.oom = true;
            return;
        };
        if !self.admit(1, add_vary, 1) {
            return;
        }
        let vary_need = self.vary.len() + add_vary;
        if !reserve_within(self.vary, vary_need, self.vary_cap) {
            self.oom = true;
            return;
        }
        let vary_base = self.vary.len();
        let hdr = CLIP_HEADER_FLOATS;
        let avail = a
            .len()
            .min(b.len())
            .min(c.len())
            .saturating_sub(hdr)
            .min(slots);
        let Some(av) = a.get(hdr..hdr + avail) else {
            return;
        };
        let Some(bv) = b.get(hdr..hdr + avail) else {
            return;
        };
        let Some(cv) = c.get(hdr..hdr + avail) else {
            return;
        };
        let (v0, v1, v2, iw1, iw2) = if prepared.swapped {
            (av, cv, bv, proj[2][3], proj[1][3])
        } else {
            (av, bv, cv, proj[1][3], proj[2][3])
        };
        let flat_mask = ctx.flat_mask;
        for (s, (((&x0, &x1), &x2), &fv)) in v0.iter().zip(v1).zip(v2).zip(cv).enumerate() {
            // Flat slots repeat the provoking value, so `(v, 0, 0)` reproduces it exactly.
            let (a0, b0, c0) = if (flat_mask >> s) & 1 != 0 {
                (fv, fv, fv)
            } else {
                (x0, x1, x2)
            };
            // `admit` already reserved this triple, so the extend cannot grow the arena.
            self.vary
                .extend_from_slice(&[a0, (b0 - a0) * iw1, (c0 - a0) * iw2]);
        }
        // Slots past the vertex stride read as 0.0, matching `vert_varying`'s fallback.
        if avail < slots {
            self.vary.resize(vary_need, 0.0);
        }
        self.commit(&prepared, vary_base);
    }

    /// Cold path: clips against the near and far planes, then fans the resulting polygon.
    #[cold]
    #[inline(never)]
    fn emit_clipped_triangle(
        &mut self,
        a: &[f32],
        b: &[f32],
        c: &[f32],
        scratch: &mut ClipScratch,
    ) {
        let stride = a.len();
        let ClipScratch {
            poly,
            scratch: buf,
            proj,
            va,
            vb,
            vc,
        } = scratch;
        for (dst, &src) in poly[0].iter_mut().zip(a) {
            *dst = src;
        }
        for (dst, &src) in poly[1].iter_mut().zip(b) {
            *dst = src;
        }
        for (dst, &src) in poly[2].iter_mut().zip(c) {
            *dst = src;
        }
        let n = clip_halfspace(poly, 3, stride, buf, ClipPlane::BehindEye);
        if n < 3 {
            return;
        }
        let n = clip_halfspace(buf, n, stride, poly, ClipPlane::Near);
        if n < 3 {
            return;
        }
        // Far plane `z <= w`: geometry beyond it is cut away instead of flattening to 1.0.
        let n = clip_halfspace(poly, n, stride, buf, ClipPlane::Far);
        if n < 3 {
            return;
        }
        for i in 0..n {
            let Some(row) = buf.get(i) else { return };
            let Some((pos, z, inv_w)) =
                project_clipped_vertex(row, self.ctx.state, self.ctx.height)
            else {
                return;
            };
            if let Some(p) = proj.get_mut(i) {
                *p = [pos[0], pos[1], z, inv_w];
            }
        }
        let slots = self.ctx.vary_stride;
        // A source vertex at or behind the eye has no unclipped winding to cull against.
        let winding_known = a.get(3).copied().unwrap_or(0.0) > 0.0
            && b.get(3).copied().unwrap_or(0.0) > 0.0
            && c.get(3).copied().unwrap_or(0.0) > 0.0;
        for i in 1..n - 1 {
            let (Some(row0), Some(row_i), Some(row_i1)) = (buf.first(), buf.get(i), buf.get(i + 1))
            else {
                continue;
            };
            for (s, out) in va.iter_mut().enumerate().take(slots) {
                // Flat slots repeat the provoking value, so `(v, 0, 0)` reproduces it.
                *out = if self.ctx.is_flat(s) {
                    vert_varying(c, s)
                } else {
                    vert_varying(row0, s)
                };
            }
            for (s, out) in vb.iter_mut().enumerate().take(slots) {
                *out = if self.ctx.is_flat(s) {
                    vert_varying(c, s)
                } else {
                    vert_varying(row_i, s)
                };
            }
            for (s, out) in vc.iter_mut().enumerate().take(slots) {
                *out = if self.ctx.is_flat(s) {
                    vert_varying(c, s)
                } else {
                    vert_varying(row_i1, s)
                };
            }
            let (Some(p0), Some(pi), Some(pi1)) = (proj.first(), proj.get(i), proj.get(i + 1))
            else {
                continue;
            };
            let va_s = va.get(..slots).unwrap_or(&[]);
            let vb_s = vb.get(..slots).unwrap_or(&[]);
            let vc_s = vc.get(..slots).unwrap_or(&[]);
            self.push(p0, pi, pi1, pi[3], pi1[3], va_s, vb_s, vc_s, winding_known);
        }
    }

    /// Winding, culling, and screen-bounds checks that run before varyings are built.
    fn prepare(
        &self,
        a: &[f32; 4],
        b: &[f32; 4],
        c: &[f32; 4],
        winding_known: bool,
    ) -> Option<PreparedPush> {
        // f64 area, differences included: a near-eye `w` makes the screen deltas huge, so
        // f32 products overflow (inf - inf = NaN) and f32 differences lose the small
        // terms, either of which silently drops a visible triangle.
        let area = (b[0] as f64 - a[0] as f64) * (c[1] as f64 - a[1] as f64)
            - (b[1] as f64 - a[1] as f64) * (c[0] as f64 - a[0] as f64);
        if !area.is_finite() || area == 0.0 {
            return None;
        }
        let area_pos = area > 0.0;
        let swapped = !area_pos;
        let front = swapped == matches!(self.ctx.state.front_face, FrontFace::Ccw);
        let culled = match self.ctx.state.cull_mode {
            CullMode::None => false,
            CullMode::FrontAndBack => true,
            // An eye-plane cut leaves the unclipped winding undefined, and `triangle_rejected`
            // defers culling for it, so culling here would drop pixels that stage keeps.
            _ if !winding_known => false,
            CullMode::Front => front,
            CullMode::Back => !front,
        };
        if culled {
            return None;
        }
        // Culling and clipping happen first, then the winding swap keeps the varyings
        // in the same vertex order as the normalized positions.
        let (b, c) = if swapped { (c, b) } else { (b, c) };
        let min_x = a[0].min(b[0]).min(c[0]);
        let max_x = a[0].max(b[0]).max(c[0]);
        let min_y = a[1].min(b[1]).min(c[1]);
        let max_y = a[1].max(b[1]).max(c[1]);
        if !(min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite()) {
            return None;
        }
        let clip = self.ctx.clip;
        // `clip.w`/`clip.h` are non-negative, so max-then-min replaces a panicking clamp.
        let (cx0, cx1) = (clip.x, clip.x + clip.w);
        let (cy0, cy1) = (clip.y, clip.y + clip.h);
        let x0 = (min_x.floor() as i32).max(cx0).min(cx1);
        let x1 = (max_x.ceil() as i32).max(cx0).min(cx1);
        let y0 = (min_y.floor() as i32).max(cy0).min(cy1);
        let y1 = (max_y.ceil() as i32).max(cy0).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        // Sample points sit at `x + 0.5`, so a triangle whose clipped box misses every
        // centre paints nothing. Rejecting here skips the area reciprocal, edge planes,
        // and varying gradients a zero-coverage triangle would still pay for.
        if !covers_a_pixel_center(min_x, max_x, min_y, max_y) {
            return None;
        }
        let inv_area = (1.0 / area.abs()) as f32;
        let depth_bias = self.depth_bias(a, b, c, inv_area);
        Some(PreparedPush {
            tri: PreparedTri {
                pos: [[a[0], a[1]], [b[0], b[1]], [c[0], c[1]]],
                z: [a[2], b[2], c[2]],
                inv_w: [a[3], b[3], c[3]],
                inv_area,
                depth_bias,
                min: [x0, y0],
                max: [x1, y1],
                front_facing: front,
                inv_inv_w: tri_affine_inv_inv_w([a[3], b[3], c[3]]),
                vary_base: 0,
            },
            swapped,
        })
    }

    /// Appends a prepared triangle and its binning footprint to the pass-2 buffers.
    fn commit(&mut self, p: &PreparedPush, vary_base: usize) {
        let tris_need = self.tris.len() + 1;
        if !reserve_within(self.tris, tris_need, self.tris_cap) {
            self.oom = true;
            return;
        }
        let tiles_need = self.tri_tiles.len() + 1;
        if !reserve_within(self.tri_tiles, tiles_need, self.tris_cap) {
            self.oom = true;
            return;
        }
        let clip = self.ctx.clip;
        let (x0, y0) = (p.tri.min[0], p.tri.min[1]);
        let (x1, y1) = (p.tri.max[0], p.tri.max[1]);
        let mut tri = p.tri;
        tri.vary_base = vary_base;
        self.tris.push(tri);
        let (tx0, tx1) = ((x0 - clip.x) / TILE_SIZE, (x1 - 1 - clip.x) / TILE_SIZE);
        let (ty0, ty1) = ((y0 - clip.y) / TILE_SIZE, (y1 - 1 - clip.y) / TILE_SIZE);
        self.tri_tiles.push([tx0, ty0, tx1, ty1]);
        if tx0 == tx1 && ty0 == ty1 {
            if let Ok(tile) = usize::try_from(ty0 * self.tiles_x + tx0) {
                if let Some(count) = self.bin_counts.get_mut(tile) {
                    *count += 1;
                }
            }
        } else {
            count_tri_bins(self.bin_counts, self.tiles_x, tx0, ty0, tx1, ty1);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        a: &[f32; 4],
        b: &[f32; 4],
        c: &[f32; 4],
        iw1: f32,
        iw2: f32,
        va: &[f32],
        vb: &[f32],
        vc: &[f32],
        winding_known: bool,
    ) {
        let Some(p) = self.prepare(a, b, c, winding_known) else {
            return;
        };
        let Some(add_vary) = va.len().checked_mul(3) else {
            self.oom = true;
            return;
        };
        if !self.admit(1, add_vary, 1) {
            return;
        }
        let vary_need = self.vary.len() + add_vary;
        if !reserve_within(self.vary, vary_need, self.vary_cap) {
            self.oom = true;
            return;
        }
        let vary_base = self.vary.len();
        let (o0, o1, o2) = if p.swapped {
            (va, vc, vb)
        } else {
            (va, vb, vc)
        };
        let (iw1, iw2) = if p.swapped { (iw2, iw1) } else { (iw1, iw2) };
        for ((&a, &b), &c) in o0.iter().zip(o1).zip(o2) {
            self.vary.push(a);
            self.vary.push((b - a) * iw1);
            self.vary.push((c - a) * iw2);
        }
        self.commit(&p, vary_base);
    }

    /// `glPolygonOffset` bias from the maximum window-depth slope of the triangle.
    fn depth_bias(&self, a: &[f32; 4], b: &[f32; 4], c: &[f32; 4], inv_area: f32) -> f32 {
        let state = self.ctx.state;
        if !state.polygon_offset_enabled {
            return 0.0;
        }
        let e = PreparedTri {
            pos: [[a[0], a[1]], [b[0], b[1]], [c[0], c[1]]],
            z: [a[2], b[2], c[2]],
            inv_w: [a[3], b[3], c[3]],
            inv_area,
            depth_bias: 0.0,
            min: [0, 0],
            max: [0, 0],
            front_facing: true,
            inv_inv_w: tri_affine_inv_inv_w([a[3], b[3], c[3]]),
            vary_base: 0,
        };
        let edges = e.edges();
        let dzdx = ((e.z[1] - e.z[0]) * edges[1].a + (e.z[2] - e.z[0]) * edges[2].a) * inv_area;
        let dzdy = ((e.z[1] - e.z[0]) * edges[1].b + (e.z[2] - e.z[0]) * edges[2].b) * inv_area;
        let slope = dzdx.abs().max(dzdy.abs());
        let r = 1.0 / 16_777_216.0;
        state.polygon_offset_factor * slope + state.polygon_offset_units * r
    }
}

/// The arena stores one interleaved `(v0, (v1-v0)*iw1, (v2-v0)*iw2)` triple per varying
/// slot, so a quad reads three adjacent floats and needs two weights, not three.
#[inline(always)]
fn vary_triple(vary: &[f32], base: usize, slot: usize) -> (f32, f32, f32) {
    let at = base + 3 * slot;
    (
        vary.get(at).copied().unwrap_or(0.0),
        vary.get(at + 1).copied().unwrap_or(0.0),
        vary.get(at + 2).copied().unwrap_or(0.0),
    )
}

/// Perspective-correct varying from the interleaved triple at `slot`, with the per-quad
/// weights `pw1 = w1/inv_w` and `pw2 = w2/inv_w` already scaled by the stored `iw`.
/// Both products are fused (`d2*pw2 + d1*pw1 + v0`), so a varying costs two `vfmadd`s.
#[inline(always)]
fn interp_varying(vary: &[f32], base: usize, slot: usize, pw1: Lane4, pw2: Lane4) -> Lane4 {
    let (v0, d1, d2) = vary_triple(vary, base, slot);
    let base = Lane4::splat_f32(d1).mul_add(pw1, Lane4::splat_f32(v0));
    Lane4::splat_f32(d2).mul_add(pw2, base)
}

/// Per-triangle lane constants `[splat(v0), splat(v1 - v0), splat(v2 - v0)]` for one
/// linearly interpolated attribute, so a quad only needs two mul/add pairs.
type Triple = [Lane4; 3];

/// Splats the two-weight form of a per-vertex triple once per triangle, not per quad.
#[inline(always)]
fn tri_lane(v: [f32; 3]) -> Triple {
    [
        Lane4::splat_f32(v[0]),
        Lane4::splat_f32(v[1] - v[0]),
        Lane4::splat_f32(v[2] - v[0]),
    ]
}

/// Perspective-correct reciprocal `1/w`, clamped away from zero.
#[inline(always)]
fn inv_w_of(c: &Triple, w1: Lane4, w2: Lane4) -> Lane4 {
    let mut inv_w = c[0].add(w1.mul(c[1])).add(w2.mul(c[2]));
    if inv_w.le(Lane4::zero()).mask_any() {
        inv_w = inv_w.max(Lane4::splat_f32(f32::MIN_POSITIVE));
    }
    inv_w
}

/// Window `z` from pre-splatted per-triangle lane constants.
#[inline(always)]
fn interp_depth_lane(zc: &Triple, w1: Lane4, w2: Lane4, bias: f32) -> Lane4 {
    let z = zc[0].add(w1.mul(zc[1])).add(w2.mul(zc[2]));
    if bias != 0.0 {
        z.add(Lane4::splat_f32(bias))
    } else {
        z
    }
}

/// Per-triangle state of the opaque early-Z walk: splatted edge functions with a per-row
/// `ey` term, depth constants, and clipped bounds, kept in memory across the quad loop.
struct ZlessTri {
    ea: [Lane4; 3],
    eb: [Lane4; 3],
    ec: [Lane4; 3],
    ey: [Lane4; 3],
    zc: Triple,
    iwc: Triple,
    /// `1 / gl_FragCoord.w` when all vertices share one reciprocal `w`, else `None`.
    const_inv_inv_w: Option<Lane4>,
    inv_area: Lane4,
    /// Per-edge fill-rule acceptance threshold.
    eth: [Lane4; 3],
    /// Clipped screen AABB: `min` inclusive, `max` exclusive.
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    /// Quad sample-point lane offsets, so `quad_xs`/`quad_ys` need no float constants.
    x_bias: Lane4,
    y_bias: Lane4,
    /// Splat of the first vertex's `1 / w`, read from memory inside quad loops.
    inv_w: Lane4,
    /// Per-triangle depth bias, read from memory inside quad loops.
    bias: f32,
    /// Zero integer read from memory so the quad sample-point conversions stay in the loop.
    zero_i: i32,
    /// Zero lane vector kept in memory so loops reload it instead of spilling a constant.
    zero: Lane4,
    /// One lane vector kept in memory so loops reload it instead of spilling a constant.
    one: Lane4,
    /// Smallest positive lane vector, kept in memory for the same reason.
    min_pos: Lane4,
    /// Quad stride vector (`+2.0` per sample lane), kept in memory for the same reason.
    two: Lane4,
    /// Written by `flush` so the optimizer treats the flush call as modifying this struct
    /// and reloads the per-triangle vectors instead of spilling them across loops.
    sink: u32,
}

impl Default for ZlessTri {
    fn default() -> Self {
        Self {
            ea: [Lane4::zero(); 3],
            eb: [Lane4::zero(); 3],
            ec: [Lane4::zero(); 3],
            ey: [Lane4::zero(); 3],
            zc: [Lane4::zero(); 3],
            iwc: [Lane4::zero(); 3],
            const_inv_inv_w: None,
            inv_area: Lane4::zero(),
            eth: [Lane4::zero(); 3],
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
            x_bias: Lane4::from_f32s(0.5, 1.5, 0.5, 1.5),
            y_bias: Lane4::from_f32s(0.5, 0.5, 1.5, 1.5),
            inv_w: Lane4::zero(),
            bias: 0.0,
            zero_i: 0,
            zero: Lane4::zero(),
            one: Lane4::splat_f32(1.0),
            min_pos: Lane4::splat_f32(f32::MIN_POSITIVE),
            two: Lane4::splat_f32(2.0),
            sink: 0,
        }
    }
}

/// Refreshes the per-row edge term `b*y + c` in place, keeping the row constants out
/// of the caller's vector live ranges.
#[inline(never)]
fn compute_zless_ey(zless: &mut ZlessTri, qy: i32) {
    let ys = Lane4::from_f32s(
        qy as f32 + 0.5,
        qy as f32 + 0.5,
        qy as f32 + 1.5,
        qy as f32 + 1.5,
    );
    zless.ey = [
        zless.eb[0].mul(ys).add(zless.ec[0]),
        zless.eb[1].mul(ys).add(zless.ec[1]),
        zless.eb[2].mul(ys).add(zless.ec[2]),
    ];
}

/// Sample x coordinates of the 2x2 quad whose top-left pixel is `qx`, from lane offsets.
/// The zero addend is loaded from `zless` so the coordinate conversion cannot be hoisted
/// across a flush or queue call and spilled; adding `0` leaves the coordinate bit-exact.
#[inline(always)]
fn quad_xs(qx: i32, zless: &ZlessTri) -> Lane4 {
    Lane4::splat_f32(qx.wrapping_add(zless.zero_i) as f32).add(zless.x_bias)
}

/// Sample y coordinates of the 2x2 quad whose top-left pixel is `qy`, from lane offsets.
#[inline(always)]
fn quad_ys(qy: i32, zless: &ZlessTri) -> Lane4 {
    Lane4::splat_f32(qy.wrapping_add(zless.zero_i) as f32).add(zless.y_bias)
}

/// `1 / gl_FragCoord.w` when all three vertices share one positive reciprocal `w`.
#[inline(always)]
fn tri_const_inv_inv_w(iw: [f32; 3]) -> Option<Lane4> {
    let bits = iw.map(f32::to_bits);
    if iw[0] > 0.0 && bits[0] == bits[1] && bits[1] == bits[2] {
        Some(Lane4::splat_f32(1.0 / iw[0]))
    } else {
        None
    }
}

/// Splats the per-triangle constants once per tile-triangle. Outlined so the splats are
/// built after the caller's pending-batch flush instead of spilling across it.
#[inline(never)]
fn zless_tri(zless: &mut ZlessTri, tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) {
    let edges = tri.edges();
    let iw = tri.inv_w;
    let const_inv_inv_w = tri_const_inv_inv_w(iw);
    // The lane-offset and identity fields are set once by `Default` and never change.
    zless.ea = [
        Lane4::splat_f32(edges[0].a),
        Lane4::splat_f32(edges[1].a),
        Lane4::splat_f32(edges[2].a),
    ];
    zless.eb = [
        Lane4::splat_f32(edges[0].b),
        Lane4::splat_f32(edges[1].b),
        Lane4::splat_f32(edges[2].b),
    ];
    zless.ec = [
        Lane4::splat_f32(edges[0].c),
        Lane4::splat_f32(edges[1].c),
        Lane4::splat_f32(edges[2].c),
    ];
    zless.ey = [Lane4::zero(); 3];
    zless.zc = tri_lane(tri.z);
    zless.iwc = tri_lane(iw);
    zless.const_inv_inv_w = const_inv_inv_w;
    zless.inv_area = Lane4::splat_f32(tri.inv_area);
    zless.eth = edge_thresholds(&edges);
    zless.x0 = x0;
    zless.y0 = y0;
    zless.x1 = x1;
    zless.y1 = y1;
    zless.inv_w = Lane4::splat_f32(iw[0]);
    zless.bias = tri.depth_bias;
    zless.sink = 0;
}

/// One quad's texture sample and RGBA8 pack for the sampled opaque span. The `zless.sink`
/// write makes the call modify the span's early-Z struct, so its per-triangle vectors stay
/// in memory and the pack constants never span the caller's loop.
#[inline(never)]
fn sample_2d_packed(
    samplers: &dyn TextureSampler,
    zless: &mut ZlessTri,
    qx: i32,
    sampler_slot: u8,
    u: Lane4,
    v: Lane4,
) -> [[u8; 4]; 4] {
    zless.sink = qx as u32;
    let sampled = samplers.sample_2d(sampler_slot, u, v);
    pack_rgba8_quad(sampled[0], sampled[1], sampled[2], sampled[3])
}

/// Cold sampled-batch fallback for mirrored wraps or UVs past the packed kernel range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_batch_fallback(
    cache: &mut TileCache,
    tile: Rect,
    unit: Fast2DUnit<'_>,
    u_buf: &[Lane4; 4],
    v_buf: &[Lane4; 4],
    qx_buf: &[i32; 4],
    qy_buf: &[i32; 4],
    cov_buf: &[u32; 4],
    n: usize,
    alpha_byte: u8,
) -> u32 {
    let active = if n == QUADS_PER_BATCH {
        Lane16([Lane4::all_ones(); 4])
    } else {
        Lane16(core::array::from_fn(|q| {
            if q < n {
                Lane4::all_ones()
            } else {
                Lane4::zero()
            }
        }))
    };
    let u16 = Lane16(*u_buf);
    let v16 = Lane16(*v_buf);
    let mut rgba = [Lane16::zero(); 4];
    unit.sample_into(&u16, &v16, &active, &mut rgba);
    let mut rows = 0u32;
    for q in 0..n {
        let [p0, p1, p2, p3] =
            pack_rgba8_quad(rgba[0].0[q], rgba[1].0[q], rgba[2].0[q], rgba[3].0[q]);
        let px = [
            [p0[0], p0[1], p0[2], p0[3] | alpha_byte],
            [p1[0], p1[1], p1[2], p1[3] | alpha_byte],
            [p2[0], p2[1], p2[2], p2[3] | alpha_byte],
            [p3[0], p3[1], p3[2], p3[3] | alpha_byte],
        ];
        let qx = qx_buf[q];
        let qy = qy_buf[q];
        let cov = cov_buf[q];
        if cov == 0xF {
            let lane0 = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
            cache.color[lane0] = px[0];
            cache.color[(lane0 + 1) & TILE_MASK] = px[1];
            cache.color[(lane0 + TILE_STRIDE) & TILE_MASK] = px[2];
            cache.color[(lane0 + TILE_STRIDE + 1) & TILE_MASK] = px[3];
        } else {
            let mut m = cov;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let p = qx + (i as i32 & 1);
                let y = qy + (i as i32 >> 1);
                let idx = ((y - tile.y) as usize * TILE_STRIDE + (p - tile.x) as usize) & TILE_MASK;
                cache.color[idx] = px[i & 3];
            }
        }
        rows |= quad_row_mask(qy, tile.y, cov);
    }
    rows
}

/// Writes up to four sampled quads from one 16-lane `Fast2DUnit` batch into the tile cache.
/// The packed kernel returns interleaved RGBA8 quads directly, with no f32 pack pass.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_batch(
    cache: &mut TileCache,
    tile: Rect,
    unit: Fast2DUnit<'_>,
    u_buf: &[Lane4; 4],
    v_buf: &[Lane4; 4],
    qx_buf: &[i32; 4],
    qy_buf: &[i32; 4],
    cov_buf: &[u32; 4],
    n: usize,
    alpha_byte: u8,
) -> u32 {
    let u16 = Lane16(*u_buf);
    let v16 = Lane16(*v_buf);
    let qm = ((1u16 << n.min(QUADS_PER_BATCH)) - 1) as u8;
    let mut px = [[0u8; 4]; 16];
    if !unit.sample_u8_packed_4quads(&u16, &v16, qm, alpha_byte, &mut px) {
        return write_sampled_quad_batch_fallback(
            cache, tile, unit, u_buf, v_buf, qx_buf, qy_buf, cov_buf, n, alpha_byte,
        );
    }
    let mut rows = 0u32;
    for q in 0..n {
        let ql = q & QUAD_MASK;
        let base = ql * 4;
        let (p0, p1, p2, p3) = (px[base], px[base + 1], px[base + 2], px[base + 3]);
        let qx = qx_buf[ql];
        let qy = qy_buf[ql];
        let cov = cov_buf[ql];
        if cov == 0xF {
            let lane0 = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
            cache.color[lane0] = p0;
            cache.color[(lane0 + 1) & TILE_MASK] = p1;
            cache.color[(lane0 + TILE_STRIDE) & TILE_MASK] = p2;
            cache.color[(lane0 + TILE_STRIDE + 1) & TILE_MASK] = p3;
        } else {
            let mut m = cov;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let p = qx + (i as i32 & 1);
                let y = qy + (i as i32 >> 1);
                let idx = ((y - tile.y) as usize * TILE_STRIDE + (p - tile.x) as usize) & TILE_MASK;
                cache.color[idx] = px[base + (i & 3)];
            }
        }
        rows |= quad_row_mask(qy, tile.y, cov);
    }
    rows
}

/// Cold sampled-strip fallback for mirrored wraps or UVs past the packed kernel range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_strip_fallback(
    cache: &mut TileCache,
    tile: Rect,
    unit: Fast2DUnit<'_>,
    u_buf: &[Lane4; 4],
    v_buf: &[Lane4; 4],
    qx: i32,
    qy: i32,
    alpha_byte: u8,
) {
    let active = Lane16([Lane4::all_ones(); 4]);
    let u16 = Lane16(*u_buf);
    let v16 = Lane16(*v_buf);
    let mut rgba = [Lane16::zero(); 4];
    unit.sample_into(&u16, &v16, &active, &mut rgba);
    let ly = (qy - tile.y) as usize;
    let lx = (qx - tile.x) as usize;
    let base = ly * TILE_STRIDE + lx;
    let Some((head, tail)) = cache.color.split_at_mut_checked(base + TILE_STRIDE) else {
        return;
    };
    let Some(top) = head.get_mut(base..base + 8) else {
        return;
    };
    let Some(bot) = tail.get_mut(..8) else { return };
    for q in 0..4 {
        let [p0, p1, p2, p3] =
            pack_rgba8_quad(rgba[0].0[q], rgba[1].0[q], rgba[2].0[q], rgba[3].0[q]);
        let at = q * 2;
        top[at] = [p0[0], p0[1], p0[2], p0[3] | alpha_byte];
        top[at + 1] = [p1[0], p1[1], p1[2], p1[3] | alpha_byte];
        bot[at] = [p2[0], p2[1], p2[2], p2[3] | alpha_byte];
        bot[at + 1] = [p3[0], p3[1], p3[2], p3[3] | alpha_byte];
    }
}

/// Writes four horizontally adjacent fully covered sampled quads as one 16-lane sample
/// batch. The caller proved all four quads lie inside the tile, so each pixel row is one
/// contiguous 8-pixel copy and no per-pixel coverage or row mask is needed.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_strip(
    cache: &mut TileCache,
    tile: Rect,
    unit: Fast2DUnit<'_>,
    u_buf: &[Lane4; 4],
    v_buf: &[Lane4; 4],
    qx: i32,
    qy: i32,
    alpha_byte: u8,
) {
    let u16 = Lane16(*u_buf);
    let v16 = Lane16(*v_buf);
    let mut px = [[0u8; 4]; 16];
    if !unit.sample_u8_packed_4quads(&u16, &v16, 0xF, alpha_byte, &mut px) {
        write_sampled_quad_strip_fallback(cache, tile, unit, u_buf, v_buf, qx, qy, alpha_byte);
        return;
    }
    let ly = (qy - tile.y) as usize;
    let lx = (qx - tile.x) as usize;
    let base = ly * TILE_STRIDE + lx;
    let top_px = [px[0], px[1], px[4], px[5], px[8], px[9], px[12], px[13]];
    let bot_px = [px[2], px[3], px[6], px[7], px[10], px[11], px[14], px[15]];
    if let Some(top) = cache.color.get_mut(base..base + 8) {
        top.copy_from_slice(&top_px);
    }
    let bot_base = base + TILE_STRIDE;
    if let Some(bot) = cache.color.get_mut(bot_base..bot_base + 8) {
        bot.copy_from_slice(&bot_px);
    }
}

/// Clipped tile-local AABB of one triangle, returned scalar so the dispatch keeps no
/// vector bounds live across its calls.
#[inline(never)]
fn tri_bounds(tri: &PreparedTri, tile: Rect) -> (i32, i32, i32, i32) {
    (
        tri.min[0].max(tile.x),
        tri.min[1].max(tile.y),
        tri.max[0].min(tile.x + tile.w),
        tri.max[1].min(tile.y + tile.h),
    )
}

/// Per-lane coverage of one quad from the clipped box alone, used when the triangle is
/// proved to cover every sample inside that box.
#[inline(always)]
fn quad_cov_bounds(qx: i32, qy: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> u32 {
    let mut cov = 0xFu32;
    if qx < x0 {
        cov &= !0b0101;
    }
    if qx + 1 >= x1 {
        cov &= !0b1010;
    }
    if qy < y0 {
        cov &= !0b0011;
    }
    if qy + 1 >= y1 {
        cov &= !0b1100;
    }
    cov
}

/// Tiled rasterization over the prepared triangles of one draw.
struct Raster<'a> {
    ctx: &'a DrawCtx<'a>,
    tris: &'a [PreparedTri],
    vary: &'a [f32],
    batch: &'a mut Batch,
    target: &'a mut RenderTarget,
    cache: Option<&'a mut TileCache>,
    vm: &'a mut ShaderVm,
    hiz: &'a mut HizState,
    consts: &'a mut VrsConsts,
    tile: &'a mut Rect,
    zless: ZlessTri,
    vm_ready: bool,
    /// Per-draw fast-path predicates, so `flush` never re-derives them per batch.
    fast_opaque: bool,
    fast_opaque_discard: bool,
    opaque_untested: bool,
    /// 4-wide blend formula, or `None` when this draw keeps the general path.
    blend_fast: BlendFastKind,
    /// Per-draw depth state cached for the flushes, avoiding the ctx pointer chain per batch.
    flush_depth_test: bool,
    flush_write_depth: bool,
    flush_depth_func: CompareFunc,
    /// Per-draw `0` or `0xFF00_0000` alpha override for packed RGBA8 writes.
    flush_alpha_or: u32,
    /// Per-draw 2x2 quality flag, cached for the blend flushes.
    flush_vrs_2x2: bool,
    /// True when any varying or `gl_FragCoord.w` needs `1 / w`.
    need_inv_w: bool,
    /// True when window `z` is read for a depth test/write or `gl_FragCoord.z`.
    needs_z: bool,
    /// Per-draw generic-quad predicates, so the per-quad call never re-derives them.
    quad_path_a: bool,
    quad_generic: bool,
    quad_skip_weights: bool,
    /// Depth func is `LEQUAL`, so early-Z accepts equal depth instead of rejecting it.
    lequal: bool,
    /// Depth func is read-only (`EQUAL`/`GREATER`/`GEQUAL`) with `depthMask(false)`:
    /// SIMD early-Z writes color only.
    read_only_zless: bool,
    /// Depth-only draw: no color, no discard/stencil/frag-depth, so skip shading entirely.
    depth_only: bool,
    /// Whole-program native fragment kernel, or `None` when the VM must shade.
    native_kernel: Option<&'a NativeFragKernel>,
    /// Native color kernel on the opaque early-Z path, so `flush` packs `outs` directly.
    native_opaque: bool,
    /// Native color kernel whose `flush` can pack bytes without the per-pixel path.
    native_pack: bool,
    /// Single `Rgba32F` target fast flush: `0` none, `1` opaque, `2` additive.
    f32_flush_kind: u8,
    /// Opaque depth-tested draw whose constant-color triangles can write the cache directly.
    opaque_const: bool,
    /// True while `hiz_max` is valid and depth writes can tighten it.
    hiz_track: bool,
    /// True when `draw_lines` may pack line fragments into the 16-lane batch.
    line_batch: bool,
    /// True when this draw packs 16 quad centres into one 16-lane fragment batch.
    vrs: bool,
    /// True when VRS packs 4x4 super-quads whose lanes are 2 pixels apart, so implicit-LOD
    /// samplers apply the coarse bias.
    vrs_coarse: bool,
    /// Test-only: plane rows this draw stored, proving the dirty-row elision.
    #[cfg(test)]
    store_rows_written: usize,
    /// Test-only: color rows this draw loaded lazily on demand.
    #[cfg(test)]
    color_rows_loaded: u64,
    /// Test-only: tiles this draw filled through the solid tile path.
    #[cfg(test)]
    solid_path_tiles: usize,
    /// Test-only: full quads this draw wrote through the discard fast path.
    #[cfg(test)]
    discard_full_quads: usize,
    /// Test-only: quad centres this draw queued through 2x2 VRS.
    #[cfg(test)]
    vrs_quads_pushed: usize,
    /// Test-only: 2x2 sub-quads this draw evaluated in the coarse VRS walk.
    #[cfg(test)]
    vrs_sub_quads: usize,
    /// Test-only: whole tiles the persistent 8x8 bound skipped before any plane load.
    #[cfg(test)]
    hiz_tiles_skipped: usize,
    /// Test-only: keeps the target's 8x8 bound across draws, so a benchmark can disable it.
    #[cfg(test)]
    persistent_hiz: bool,
    /// Test-only: forces the scalar `gl_FragDepth` flush as a differential reference.
    #[cfg(test)]
    force_scalar_frag_depth: bool,
    /// Test-only: forces the generic VRS super-quad path as a differential reference.
    #[cfg(test)]
    force_vrs_generic: bool,
    /// Test-only: quads that took the direct affine strip path.
    #[cfg(test)]
    direct_affine_quads: usize,
    /// Test-only: native fragment kernel evaluations that completed.
    #[cfg(test)]
    native_evals: u64,
    /// Test-only: batched `Rgba32F` target flushes that ran.
    #[cfg(test)]
    f32_fast_flushes: u64,
    /// Test-only: direct untiled `RGBA8` target flushes that ran.
    #[cfg(test)]
    rgba8_target_flushes: u64,
    /// Test-only: quads that passed the read-only depth early-Z walk.
    #[cfg(test)]
    read_only_zless_quads: usize,
}

/// Runtime-indexed cold flush dispatch: `wasm-opt -O3` inlines every single-caller
/// `#[inline(never)]` helper into `Raster::flush`, so the cold VRS, depth-only,
/// `gl_FragDepth`, and MRT flushes are reached through one table call instead.
type ColdFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32, u32, bool);

/// Runtime-indexed hot flush dispatch so `flush` stays small while each commit loop keeps
/// its own frame and register allocation.
type HotFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32, u32, bool);

fn hot_flush_opaque(r: &mut Raster<'_>, write_mask: u32, _early: u32, _front: bool) {
    r.flush_opaque(write_mask);
}
fn hot_flush_blend(r: &mut Raster<'_>, write_mask: u32, _early: u32, _front: bool) {
    r.flush_alpha_blend_cached(write_mask);
}
fn hot_flush_discard(r: &mut Raster<'_>, alive_bits: u32, _early: u32, _front: bool) {
    r.flush_discard_cached(alive_bits);
}
fn hot_flush_single(r: &mut Raster<'_>, alive_bits: u32, early: u32, front: bool) {
    r.flush_single(alive_bits, early, front);
}

/// Runtime-indexed cached blend flush: fixed-point family codes `0..=5`, or `6` for the
/// generic float/canvas loop.
type BlendCachedFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32);

fn blend_cached_flush_fixed_0(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA>(mask);
}
fn blend_cached_flush_fixed_1(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE_ALPHA>(mask);
}
fn blend_cached_flush_fixed_2(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_PREMULT>(mask);
}
fn blend_cached_flush_fixed_3(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE>(mask);
}
fn blend_cached_flush_fixed_4(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(mask);
}
fn blend_cached_flush_fixed_5(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE_KEEP>(mask);
}
fn blend_cached_flush_generic(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<false, 0>(mask);
}

const BLEND_CACHED_FLUSH: [BlendCachedFlushFn; 7] = [
    blend_cached_flush_fixed_0,
    blend_cached_flush_fixed_1,
    blend_cached_flush_fixed_2,
    blend_cached_flush_fixed_3,
    blend_cached_flush_fixed_4,
    blend_cached_flush_fixed_5,
    blend_cached_flush_generic,
];

/// `(code << 1) | lequal`: `0` = opaque, `1` = fast blend, `2` = discard cached,
/// `3` = single. Each entry is duplicated across the runtime `lequal` bit so the index
/// never folds to a direct call.
const HOT_FLUSH: [HotFlushFn; 8] = [
    hot_flush_opaque,
    hot_flush_opaque,
    hot_flush_blend,
    hot_flush_blend,
    hot_flush_discard,
    hot_flush_discard,
    hot_flush_single,
    hot_flush_single,
];

fn cold_flush_vrs(r: &mut Raster<'_>, _alive: u32, _early: u32, _front: bool) {
    r.flush_vrs();
}

fn cold_flush_native_depth(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    let write_mask = alive & early;
    if write_mask != 0 {
        r.flush_native_depth(write_mask);
    }
}

fn cold_flush_frag_depth(r: &mut Raster<'_>, alive: u32, _early: u32, front: bool) {
    r.flush_single_frag_depth(alive, front);
}

fn cold_flush_mrt(r: &mut Raster<'_>, alive: u32, early: u32, front: bool) {
    r.flush_mrt(alive, early, front);
}

fn cold_flush_mrt_generic_back(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    r.flush_mrt_generic::<false>(alive, early);
}

fn cold_flush_mrt_generic_front(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    r.flush_mrt_generic::<true>(alive, early);
}

/// `0` = back-facing, `1` = front-facing generic MRT fallback. Two distinct entries keep
/// `wasm-opt` from inlining the per-pixel fallback back into `flush_mrt`.
const MRT_GENERIC: [ColdFlushFn; 2] = [cold_flush_mrt_generic_back, cold_flush_mrt_generic_front];

fn cold_flush_mrt_frag_depth(r: &mut Raster<'_>, alive: u32, _early: u32, front: bool) {
    r.flush_mrt_frag_depth(alive, front);
}

fn cold_flush_f32_opaque(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    r.flush_f32_target_quads(alive & early, false);
}

fn cold_flush_f32_additive(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    r.flush_f32_target_quads(alive & early, true);
}

/// `0` = opaque, `1` = additive.
const F32_TARGET_FLUSH: [ColdFlushFn; 2] = [cold_flush_f32_opaque, cold_flush_f32_additive];

type VrsF32FlushFn = for<'a, 'b> fn(&'a mut Raster<'b>);

fn cold_vrs_f32_opaque(r: &mut Raster<'_>) {
    r.flush_vrs_f32::<false>();
}

fn cold_vrs_f32_additive(r: &mut Raster<'_>) {
    r.flush_vrs_f32::<true>();
}

/// `0` = opaque, `1` = additive.
const VRS_F32_FLUSH: [VrsF32FlushFn; 2] = [cold_vrs_f32_opaque, cold_vrs_f32_additive];

/// Runtime-indexed VRS cache flush dispatch, keeping the opaque and blend commit loops
/// out of `cold_flush_vrs` so its frame and code stay small.
type VrsCacheFlushFn = for<'a, 'b, 'c, 'd> fn(
    &'a mut TileCache,
    &'b Batch,
    i32,
    i32,
    usize,
    bool,
    bool,
    u32,
    BlendFastKind,
    &'c mut [u64; 16],
    &'d mut [f32; 16],
) -> bool;

fn vrs_cache_flush_opaque(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    _kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    flush_vrs_opaque(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        hiz_written,
        hiz_written_z,
    )
}

fn vrs_cache_flush_blend(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    flush_vrs_blend(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        kind,
        hiz_written,
        hiz_written_z,
    )
}

/// `0` = opaque, `1` = fast blend.
const VRS_CACHE_FLUSH: [VrsCacheFlushFn; 2] = [vrs_cache_flush_opaque, vrs_cache_flush_blend];

type Rgba8TargetFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32) -> bool;

fn target_flush_none(_r: &mut Raster<'_>, _mask: u32) -> bool {
    false
}

/// Untiled linear-RGBA8 flush: writes each quad's surviving lanes straight into the
/// target plane, one SIMD pack or blend per quad. Returns false when slot 0 is not a
/// linear RGBA8 plane, so the caller keeps the general path.
#[inline(never)]
fn flush_rgba8_target_quads<const KIND: u8>(r: &mut Raster<'_>, mask: u32) -> bool {
    #[cfg(test)]
    {
        r.rgba8_target_flushes += 1;
    }
    let force = r.ctx.force_opaque_alpha;
    let alpha_or = if force { 0xFF00_0000 } else { 0 };
    let width = r.target.width as usize;
    let height = r.target.height as usize;
    let batch = &*r.batch;
    let RenderTarget { colors, .. } = &mut *r.target;
    let Some(Some(ColorPlane::Rgba8(plane))) = colors.get_mut(0) else {
        return false;
    };
    if plane.srgb {
        return false;
    }
    let bytes = &mut plane.bytes;
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let qm = (mask >> (ql * 4)) & 0xF;
        if qm == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let mut full = qm == 0xF
            && px0 >= 0
            && py0 >= 0
            && (px0 as usize) + 1 < width
            && (py0 as usize) + 1 < height;
        let top = if full {
            (py0 as usize * width + px0 as usize) * 4
        } else {
            0
        };
        let bot = top + width * 4;
        let mut dst = [0u32; 4];
        if full {
            let rows = (bytes.get(top..top + 8), bytes.get(bot..bot + 8));
            if let (Some(top_row), Some(bot_row)) = rows {
                if let (Ok(top_row), Ok(bot_row)) =
                    (<&[u8; 8]>::try_from(top_row), <&[u8; 8]>::try_from(bot_row))
                {
                    let top_word = u64::from_le_bytes(*top_row);
                    let bot_word = u64::from_le_bytes(*bot_row);
                    dst = [
                        top_word as u32,
                        (top_word >> 32) as u32,
                        bot_word as u32,
                        (bot_word >> 32) as u32,
                    ];
                } else {
                    full = false;
                }
            } else {
                full = false;
            }
        }
        if !full {
            for li in 0..4usize {
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                    continue;
                }
                let base = (py as usize * width + px as usize) * 4;
                if let Some(px_bytes) = bytes.get(base..base + 4) {
                    if let Ok(px_bytes) = <&[u8; 4]>::try_from(px_bytes) {
                        dst[li] = u32::from_le_bytes(*px_bytes);
                    }
                }
            }
        }
        let sr = batch.outs[0][0].0[ql];
        let sg = batch.outs[0][1].0[ql];
        let sb = batch.outs[0][2].0[ql];
        let sa = batch.outs[0][3].0[ql];
        let out = blend_target_quad_kind::<KIND>(sr, sg, sb, sa, dst, alpha_or);
        if full {
            let top_out = (out[0] as u64) | ((out[1] as u64) << 32);
            let bot_out = (out[2] as u64) | ((out[3] as u64) << 32);
            if let Some(row) = bytes.get_mut(top..top + 8) {
                row.copy_from_slice(&top_out.to_le_bytes());
            }
            if let Some(row) = bytes.get_mut(bot..bot + 8) {
                row.copy_from_slice(&bot_out.to_le_bytes());
            }
            continue;
        }
        for li in 0..4usize {
            if qm & (1 << li) == 0 {
                continue;
            }
            let px = px0 + (li as i32 & 1);
            let py = py0 + (li as i32 >> 1);
            if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                continue;
            }
            let base = (py as usize * width + px as usize) * 4;
            if let Some(px_bytes) = bytes.get_mut(base..base + 4) {
                px_bytes.copy_from_slice(&out[li].to_le_bytes());
            }
        }
    }
    true
}

/// `0` opaque, the six `LinearBlendKind` families, and `7` the general fallback.
const RGBA8_TARGET_FLUSH: [Rgba8TargetFlushFn; 8] = [
    flush_rgba8_target_quads::<0>,
    flush_rgba8_target_quads::<1>,
    flush_rgba8_target_quads::<2>,
    flush_rgba8_target_quads::<3>,
    flush_rgba8_target_quads::<4>,
    flush_rgba8_target_quads::<5>,
    flush_rgba8_target_quads::<6>,
    target_flush_none,
];

/// `0` = VRS, `1` = depth-only native kernel.
const EARLY_COLD_FLUSH: [ColdFlushFn; 2] = [cold_flush_vrs, cold_flush_native_depth];
/// `0` = `gl_FragDepth` single, `1` = `gl_FragDepth` MRT, `2` = MRT.
const LATE_COLD_FLUSH: [ColdFlushFn; 3] = [
    cold_flush_frag_depth,
    cold_flush_mrt_frag_depth,
    cold_flush_mrt,
];

/// Runtime-indexed covered-tile dispatch for untested draws, so the VRS and boundary
/// quad loop stays small and L1i-resident while the covered strategies keep their own
/// frames and register allocation.
type UntestedCoveredFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect);

fn untested_covered_affine(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) {
    r.tile_tri_opaque_untested_covered_affine(tri, tile);
}

fn untested_covered_full(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) {
    r.tile_tri_opaque_untested_full(tri, tile);
}

/// `0` = covered affine box, `1` = full covered tile.
const UNTESTED_COVERED: [UntestedCoveredFn; 2] = [untested_covered_affine, untested_covered_full];

/// Runtime-indexed early-Z span dispatch: bit 2 `LEQUAL`, bit 1 VRS, bit 0 covered.
/// Each loop keeps its own frame and register allocation instead of one 42 KB function.
type ZlessSpanFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, i32, i32);

fn zless_less_fine_bounds(r: &mut Raster<'_>, t: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) {
    r.zless_span_fine::<false, false>(t, x0, y0, x1, y1);
}
fn zless_less_fine_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_fine::<false, true>(t, x0, y0, x1, y1);
}
fn zless_less_vrs_bounds(r: &mut Raster<'_>, t: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) {
    r.zless_span_vrs::<false, false>(t, x0, y0, x1, y1);
}
fn zless_less_vrs_covered(r: &mut Raster<'_>, t: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) {
    r.zless_span_vrs::<false, true>(t, x0, y0, x1, y1);
}
fn zless_lequal_fine_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_fine::<true, false>(t, x0, y0, x1, y1);
}
fn zless_lequal_fine_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_fine::<true, true>(t, x0, y0, x1, y1);
}
fn zless_lequal_vrs_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_vrs::<true, false>(t, x0, y0, x1, y1);
}
fn zless_lequal_vrs_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_vrs::<true, true>(t, x0, y0, x1, y1);
}

const ZLESS_SPANS: [ZlessSpanFn; 8] = [
    zless_less_fine_bounds,
    zless_less_fine_covered,
    zless_less_vrs_bounds,
    zless_less_vrs_covered,
    zless_lequal_fine_bounds,
    zless_lequal_fine_covered,
    zless_lequal_vrs_bounds,
    zless_lequal_vrs_covered,
];

/// Runtime-indexed constant-color dispatch for `tile_tri_opaque_zless`, keeping the
/// constant span paths out of the hot early-Z dispatcher's frame.
type ZlessConstFn =
    for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, i32, i32, bool) -> bool;

fn zless_const_less(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    interior: bool,
) -> bool {
    r.tile_tri_opaque_const::<false>(t, x0, y0, x1, y1, interior)
}
fn zless_const_lequal(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    interior: bool,
) -> bool {
    r.tile_tri_opaque_const::<true>(t, x0, y0, x1, y1, interior)
}

/// `0` = `LESS`, `1` = `LEQUAL`, selected by the runtime `lequal` field.
const ZLESS_CONST: [ZlessConstFn; 2] = [zless_const_less, zless_const_lequal];

/// Runtime-indexed VRS super-quad eval dispatch, so each eval keeps its own frame and
/// register allocation instead of living inside `tile_tri_vrs_coarse`.
type VrsEvalCoveredFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, usize) -> bool;

fn vrs_eval_covered_less(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad_covered::<false>(t, sx, sy, lane_count)
}
fn vrs_eval_covered_lequal(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad_covered::<true>(t, sx, sy, lane_count)
}

const VRS_EVAL_COVERED: [VrsEvalCoveredFn; 2] = [vrs_eval_covered_less, vrs_eval_covered_lequal];

type VrsEvalFn = for<'a, 'b> fn(
    &'a mut Raster<'b>,
    &PreparedTri,
    i32,
    i32,
    i32,
    i32,
    i32,
    i32,
    u32,
    usize,
) -> bool;

fn vrs_eval_less(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    flags: u32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad::<false>(t, sx, sy, x0, y0, x1, y1, flags, lane_count)
}
fn vrs_eval_lequal(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    flags: u32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad::<true>(t, sx, sy, x0, y0, x1, y1, flags, lane_count)
}

const VRS_EVAL: [VrsEvalFn; 2] = [vrs_eval_less, vrs_eval_lequal];

/// Runtime-indexed tile-walk dispatch so the VRS, solid, and sampled walkers stay
/// out of `draw_primitives_with` and keep their own frames and register allocation.
/// Each entry is duplicated across the runtime `lequal` bit so the index never folds.
type TileWalkFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect, u32);

fn tile_walk_vrs_coarse(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_vrs_coarse(tri, tile);
}
fn tile_walk_solid(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_solid_or_stencil(tri, tile);
}
fn tile_walk_sampled(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, aux: u32) {
    r.tile_tri_sampled_opaque(tri, tile, (aux & 0xFF) as u8, (aux >> 8) as u16);
}
/// `EQUAL`/`GREATER`/`GEQUAL` with `depthMask(false)`: read-only early-Z writes color only.
const READ_ONLY_EQUAL: u8 = 0;
const READ_ONLY_GREATER: u8 = 1;
const READ_ONLY_GEQUAL: u8 = 2;

fn tile_walk_equal(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_read_only_zless::<READ_ONLY_EQUAL>(tri, tile);
}
fn tile_walk_greater(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_read_only_zless::<READ_ONLY_GREATER>(tri, tile);
}
fn tile_walk_gequal(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_read_only_zless::<READ_ONLY_GEQUAL>(tri, tile);
}
fn tile_walk_depth_only_less(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_depth_only::<false>(tri, tile);
}
fn tile_walk_depth_only_lequal(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_depth_only::<true>(tri, tile);
}

/// `(code << 1) | lequal`: `0` = VRS coarse, `1` = solid/stencil, `2` = sampled,
/// `3` = equal early-Z, `4` = depth-only.
const TILE_WALK: [TileWalkFn; 10] = [
    tile_walk_vrs_coarse,
    tile_walk_vrs_coarse,
    tile_walk_solid,
    tile_walk_solid,
    tile_walk_sampled,
    tile_walk_sampled,
    tile_walk_equal,
    tile_walk_equal,
    tile_walk_depth_only_less,
    tile_walk_depth_only_lequal,
];

/// Read-only depth-compare walkers indexed by `0` = `EQUAL`, `1` = `GREATER`, `2` = `GEQUAL`.
const READ_ONLY_TILE_WALK: [TileWalkFn; 3] = [tile_walk_equal, tile_walk_greater, tile_walk_gequal];

/// Runtime-indexed point/line dispatch, keeping both loops out of `draw_primitives_with`.
type PointLineFn =
    for<'a, 'b> fn(&'a mut Raster<'b>, PrimitiveMode, &[f32], usize, &mut usize) -> bool;

fn draw_points_entry(
    r: &mut Raster<'_>,
    _mode: PrimitiveMode,
    vertices: &[f32],
    stride: usize,
    budget: &mut usize,
) -> bool {
    r.draw_points(vertices, stride, budget)
}
fn draw_lines_entry(
    r: &mut Raster<'_>,
    mode: PrimitiveMode,
    vertices: &[f32],
    stride: usize,
    budget: &mut usize,
) -> bool {
    r.draw_lines(mode, vertices, stride, budget)
}

/// `0` = points, `1` = lines.
const POINT_LINE_DRAW: [PointLineFn; 2] = [draw_points_entry, draw_lines_entry];

/// Runtime-indexed `gl_FragDepth` flush dispatch: `0` = cached, `1` = uncached target.
type FragDepthFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32) -> bool;

fn frag_depth_flush_cached(r: &mut Raster<'_>, alive: u32) -> bool {
    r.flush_single_frag_depth_cached(alive);
    true
}
fn frag_depth_flush_target(r: &mut Raster<'_>, alive: u32) -> bool {
    r.flush_single_frag_depth_target(alive)
}

const FRAG_DEPTH_FLUSH: [FragDepthFlushFn; 2] = [frag_depth_flush_cached, frag_depth_flush_target];

impl<'a> Raster<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ctx: &'a mut DrawCtx<'a>,
        tris: &'a [PreparedTri],
        vary: &'a [f32],
        batch: &'a mut Batch,
        target: &'a mut RenderTarget,
        cache: Option<&'a mut TileCache>,
        vm: &'a mut ShaderVm,
        native_kernel: Option<&'a NativeFragKernel>,
        hiz: &'a mut HizState,
        consts: &'a mut VrsConsts,
        tile: &'a mut Rect,
    ) -> Self {
        let fast_opaque = cache.is_some() && ctx.fast_opaque();
        let fast_opaque_discard = cache.is_some() && ctx.fast_opaque_discard();
        let opaque_untested = cache.is_some() && ctx.fast_opaque_untested();
        let color_is_rgba32f = matches!(
            target.colors[0].as_ref(),
            Some(plane) if plane.format() == ColorFormat::Rgba32F
        );
        let f32_single = cache.is_none()
            && color_is_rgba32f
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0);
        let native_kernel = if cache.is_some() || f32_single {
            native_kernel
        } else {
            None
        };
        let native_color = native_kernel.is_some_and(|k| k.writes_color());
        let native_discard = native_kernel.is_some_and(|k| k.uses_discard());
        let single_color = ctx.writes_color
            && ctx.color_outputs == 1
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4]
            && ctx.state.draw_buffers[0] == Some(0);
        let native_opaque = cache.is_some()
            && native_color
            && !native_discard
            && single_color
            && ctx.has_depth
            && !ctx.state.stencil.enabled
            && ctx.state.depth.test_enabled
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let native_pack = cache.is_some()
            && native_color
            && !native_discard
            && single_color
            && (native_opaque || !ctx.state.depth.test_enabled);
        let f32_opaque = f32_single
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4];
        let f32_additive = f32_single
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && ctx.state.blend.enabled
            && is_one_one_add_blend(&ctx.state.blend)
            && ctx.state.color_mask == [true; 4];
        let f32_flush_kind = if f32_opaque {
            1
        } else if f32_additive {
            2
        } else {
            0
        };
        let opaque_const = cache.is_some()
            && single_color
            && ctx.has_depth
            && !native_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && ctx.state.depth.test_enabled
            && ctx.state.depth.write_mask
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
            && (matches!(native_kernel, Some(NativeFragKernel::VaryingColor { .. }))
                || matches!(
                    ctx.fast_color,
                    Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
                ));
        let blend_fast = if cache.is_some() {
            ctx.blend_fast_kind()
        } else {
            BlendFastKind::None
        };
        let flush_depth_test = ctx.state.depth.test_enabled && ctx.has_depth;
        let flush_write_depth = flush_depth_test && ctx.state.depth.write_mask;
        let flush_depth_func = ctx.state.depth.func;
        let flush_alpha_or = if ctx.force_opaque_alpha {
            0xFF00_0000
        } else {
            0
        };
        let flush_vrs_2x2 = ctx.vrs_2x2;
        // A shader with derivatives or implicit-LOD sampling reads neighbouring quad lanes,
        // so it must keep the per-pixel path; the reflection flag survives compaction.
        let line_batch = ctx.line_batching
            && ctx.writes_color
            && ctx.fast_color.is_none()
            && native_kernel.is_none()
            && !ctx.program.fs.reflection.needs_quad_neighbours;
        let lequal = ctx.state.depth.func == CompareFunc::Lequal;
        let read_only_zless = cache.is_some()
            && flush_depth_test
            && !ctx.state.stencil.enabled
            && !flush_write_depth
            && matches!(
                flush_depth_func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            )
            && (fast_opaque
                || (ctx.writes_color && ctx.uses_discard && discard_cached_commit(ctx))
                || blend_fast != BlendFastKind::None);
        let depth_only = cache.is_some()
            && !ctx.writes_color
            && !ctx.uses_discard
            && !ctx.state.stencil.enabled
            && flush_write_depth
            && matches!(flush_depth_func, CompareFunc::Less | CompareFunc::Lequal);
        let need_inv_w =
            ctx.vary_stride != 0 || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_W) != 0;
        let needs_z = ctx.needs_depth || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        let quad_path_a = !ctx.writes_color && !ctx.uses_discard;
        let quad_generic = !quad_path_a && ctx.fast_color.is_none();
        let quad_trivial = matches!(
            ctx.fast_color,
            Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
        );
        let quad_skip_weights = !needs_z && (quad_path_a || quad_trivial);
        // 2x2 VRS covers the opaque, untested-opaque, and fast-blend tile paths whose flush
        // writes packed bytes. A quad-centre sample cannot reproduce discard, `gl_FragCoord`,
        // or `gl_FragDepth`; explicit screen-space derivatives are corrected by the coarse
        // packing's half derivative scale instead of disabling the rate reduction.
        let vrs = ctx.vrs_2x2
            && ctx.color_outputs <= 1
            && ctx.writes_color
            && ctx.fast_color.is_none()
            && ctx.builtin_mask & FRAG_COORD_MASK == 0
            && ((cache.is_some()
                && !ctx.uses_discard
                && !ctx.frag_depth
                && (fast_opaque || opaque_untested || blend_fast != BlendFastKind::None))
                || (f32_single && (f32_opaque || f32_additive)));
        // A mipmapped or dual-filter sampler derives its LOD from lane spacing, and an
        // explicit `dFdx`/`dFdy`/`fwidth` reads it directly, so both pack as 4x4 super-quads
        // of 2-pixel-spaced centres; every other draw keeps the tight 16-independent-quad
        // packing with no helper lanes.
        let vrs_coarse = vrs
            && cache.is_some()
            && !matches!(
                ctx.state.depth.func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            )
            && (ctx.samplers.any_mip_or_dual_filter()
                || ctx.program.fs.uses_explicit_derivatives());
        // Without a depth test no depth write can happen, so the tile cache must not
        // load or store the depth plane for the untested opaque or blend paths.
        if ctx.fast_opaque_untested()
            || ((native_pack || blend_fast != BlendFastKind::None) && !ctx.state.depth.test_enabled)
        {
            ctx.cache.depth_load = false;
            ctx.cache.depth_store = false;
        }
        let ctx: &'a DrawCtx<'a> = ctx;
        hiz.written = [0; 16];
        hiz.written_z = [0.0; 16];
        hiz.tri_blocks = 0;
        hiz.tainted = false;
        Self {
            ctx,
            tris,
            vary,
            batch,
            target,
            cache,
            vm,
            hiz,
            consts,
            tile,
            zless: ZlessTri::default(),
            vm_ready: false,
            fast_opaque,
            fast_opaque_discard,
            opaque_untested,
            blend_fast,
            flush_depth_test,
            flush_write_depth,
            flush_depth_func,
            flush_alpha_or,
            flush_vrs_2x2,
            need_inv_w,
            needs_z,
            quad_path_a,
            quad_generic,
            quad_skip_weights,
            lequal,
            read_only_zless,
            depth_only,
            native_kernel,
            native_opaque,
            native_pack,
            f32_flush_kind,
            opaque_const,
            hiz_track: false,
            line_batch,
            vrs,
            vrs_coarse,
            #[cfg(test)]
            store_rows_written: 0,
            #[cfg(test)]
            color_rows_loaded: 0,
            #[cfg(test)]
            solid_path_tiles: 0,
            #[cfg(test)]
            discard_full_quads: 0,
            #[cfg(test)]
            vrs_quads_pushed: 0,
            #[cfg(test)]
            vrs_sub_quads: 0,
            #[cfg(test)]
            hiz_tiles_skipped: 0,
            #[cfg(test)]
            persistent_hiz: true,
            #[cfg(test)]
            force_scalar_frag_depth: false,
            #[cfg(test)]
            force_vrs_generic: false,
            #[cfg(test)]
            direct_affine_quads: 0,
            #[cfg(test)]
            native_evals: 0,
            #[cfg(test)]
            f32_fast_flushes: 0,
            #[cfg(test)]
            rgba8_target_flushes: 0,
            #[cfg(test)]
            read_only_zless_quads: 0,
        }
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn run(&mut self, bin_tris: &[u32], bin_offsets: &[u32], tiles_x: i32) {
        if tiles_x <= 0 {
            return;
        }
        for (i, pair) in bin_offsets.windows(2).enumerate() {
            let [start, end] = pair else { continue };
            let start = *start as usize;
            let end = *end as usize;
            if start >= end {
                continue;
            }
            let tx = i as i32 % tiles_x;
            let ty = i as i32 / tiles_x;
            self.run_tile(bin_tris, tx, ty, start, end);
        }
    }

    /// Rasterizes one tile's bin: loads its rows, walks the selected triangle path, then
    /// stores the dirty rows and updates the persistent Hi-Z bound.
    #[inline(never)]
    fn run_tile(&mut self, bin_tris: &[u32], tx: i32, ty: i32, start: usize, end: usize) {
        let tris = self.tris;
        let clip = self.ctx.clip;
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        #[cfg(test)]
        let persistent = self.persistent_hiz;
        #[cfg(not(test))]
        let persistent = true;
        let fast_solid = self.cache.is_some() && self.ctx.fast_solid_or_stencil();
        let fast_opaque = self.fast_opaque;
        let fast_opaque_discard = self.fast_opaque_discard;
        let opaque_untested = self.opaque_untested;
        let native_opaque = self.native_opaque;
        let read_only_zless = self.read_only_zless;
        let depth_only = self.depth_only;
        // Blended, untested draws need no per-quad depth work, so they share the cheap
        // coverage loop; unlike opaque draws they must still load the destination color.
        let blend_untested =
            self.blend_fast != BlendFastKind::None && !self.ctx.state.depth.test_enabled;
        // Float draws bypass the cache, so their opaque and additive passes share the
        // untested walk too while no depth test is active.
        let f32_untested = self.f32_flush_kind != 0 && !self.ctx.state.depth.test_enabled;
        #[cfg(test)]
        let f32_untested = f32_untested && !self.force_vrs_generic;
        // Opaque depth-tested MRT draws without a cache still share the SIMD early-Z walk,
        // testing against the target depth plane and letting `flush_mrt` batch the writes.
        let mrt_opaque_zless = self.ctx.color_outputs > 1
            && self.ctx.writes_color
            && !self.ctx.uses_discard
            && !self.ctx.frag_depth
            && !self.ctx.state.stencil.enabled
            && !self.ctx.state.blend.enabled
            && self.ctx.state.color_mask == [true; 4]
            && self.ctx.has_depth
            && self.ctx.state.depth.test_enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let sampled_opaque = if self.cache.is_some() && self.ctx.opaque_direct_color {
            self.ctx.fast_color.and_then(|fast| match fast {
                TrivialFragment::Sampled2D {
                    sampler_slot,
                    uv_varying_slot,
                } => Some((sampler_slot, uv_varying_slot)),
                _ => None,
            })
        } else {
            None
        };
        // The untested opaque path touches color only, so a lone full-tile triangle can
        // shade into an unloaded tile and store it back without a 4 KB color load.
        let color_only = self.ctx.cache.color
            && !self.ctx.cache.depth_load
            && !self.ctx.cache.depth_store
            && !self.ctx.cache.stencil_load
            && !self.ctx.cache.stencil_store;
        let tile = Rect {
            x: clip.x + tx * TILE_SIZE,
            y: clip.y + ty * TILE_SIZE,
            w: TILE_SIZE,
            h: TILE_SIZE,
        };
        *self.tile = tile;
        if let Some(cache) = self.cache.as_mut() {
            cache.reset_dirty();
        }
        self.hiz_track = false;
        self.hiz.written = [0; 16];
        self.hiz.written_z = [0.0; 16];
        self.hiz.tri_blocks = 0;
        self.hiz.tainted = false;
        // One slice covers every triangle in this tile, so the loops index it unchecked.
        let Some(bin) = bin_tris.get(start..end) else {
            return;
        };
        // Only the rows any binned triangle touches need loading and storing.
        let th = (self.target.height as i32 - tile.y).clamp(0, TILE_SIZE);
        let mut row_min = TILE_SIZE;
        let mut row_max = 0;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            let lo = (tri.min[1].max(tile.y) - tile.y).clamp(0, TILE_SIZE);
            let hi = (tri.max[1].min(tile.y + th) - tile.y).clamp(0, TILE_SIZE);
            if lo < row_min {
                row_min = lo;
            }
            if hi > row_max {
                row_max = hi;
            }
        }
        if row_min >= row_max {
            return;
        }
        // A persisted 8x8 bound can prove the whole tile dead before any plane traffic.
        if persistent
            && (tile.x & (TILE_SIZE - 1)) == 0
            && (tile.y & (TILE_SIZE - 1)) == 0
            && self.hiz_rejectable()
        {
            let tx = (tile.x / TILE_SIZE) as usize;
            let ty = (tile.y / TILE_SIZE) as usize;
            let has_hiz = if let Some(cache) = self.cache.as_mut() {
                match self.target.tile_hiz_max(tx, ty) {
                    Some(hiz) => {
                        cache.hiz_max = hiz;
                        true
                    }
                    None => false,
                }
            } else {
                false
            };
            let occluded = has_hiz
                && self
                    .cache
                    .as_ref()
                    .is_some_and(|cache| self.bin_occluded(bin, tris, tile, &cache.hiz_max));
            if occluded {
                #[cfg(test)]
                {
                    self.hiz_tiles_skipped += 1;
                }
                return;
            }
        }
        let covers_tile = |t: u32| {
            tris.get(t as usize)
                .is_some_and(|tri| tri_covers_tile(tri, tile, clip, width, height))
        };
        let skip_load = color_only
            && ((opaque_untested
                && bin.len() == 1
                && bin.first().is_some_and(|&t| covers_tile(t)))
                || (sampled_opaque.is_some() && bin.iter().any(|&t| covers_tile(t))));
        if !skip_load {
            self.load_tile_rows(row_min, row_max, bin.len());
        } else if let Some(cache) = self.cache.as_mut() {
            // The full-tile overwrite writes every row, so no color load is needed.
            cache.loaded_color = u32::MAX;
        }
        if self.vrs_coarse {
            // Coarse packing only pays when a triangle spans whole super-quads, so the
            // tile switches to the per-quad fast paths for the narrow ones. The mode
            // switch flushes once per transition, never once per triangle.
            self.run_vrs_tile(bin, tris, tile);
            self.flush();
            self.vrs = true;
        } else if fast_solid {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[2 | usize::from(self.lequal)](self, tri, tile, 0);
            }
        } else if depth_only {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[8 | usize::from(self.lequal)](self, tri, tile, 0);
            }
        } else if read_only_zless {
            let code = match self.ctx.state.depth.func {
                CompareFunc::Equal => READ_ONLY_EQUAL as usize,
                CompareFunc::Greater => READ_ONLY_GREATER as usize,
                _ => READ_ONLY_GEQUAL as usize,
            };
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                READ_ONLY_TILE_WALK[code](self, tri, tile, 0);
            }
            self.flush();
        } else if fast_opaque && self.ctx.state.depth.func != CompareFunc::Equal {
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if fast_opaque_discard {
            // Cutout draws share the early-Z loop: a fragment that fails the depth
            // test writes nothing whether or not it would discard, so rejecting it
            // early is exact; `flush_discard_cached` re-tests after the shader runs.
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if native_opaque {
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if self.opaque_const {
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if opaque_untested || blend_untested || f32_untested {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                self.tile_tri_opaque_untested(tri, tile);
            }
            self.flush();
        } else if self.blend_fast != BlendFastKind::None
            && self.ctx.has_depth
            && !self.ctx.frag_depth
            && self.ctx.state.depth.test_enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
        {
            // Fast-blend draws with an early-Z-capable depth func share the opaque
            // early-Z walk; `flush` re-tests depth and blends in draw order.
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if mrt_opaque_zless {
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if let Some((sampler_slot, uv_varying_slot)) = sampled_opaque {
            let aux = u32::from(sampler_slot) | (u32::from(uv_varying_slot) << 8);
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[4 | usize::from(self.lequal)](self, tri, tile, aux);
            }
        } else {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                self.tile_tri_generic(tri, tile);
            }
            self.flush();
        }
        self.store_tile_rows(row_min, row_max);
        self.persist_tile_hiz(tile);
    }

    /// True when the depth test can reject every fragment of this draw, so a whole tile can
    /// be skipped without touching color, depth, or stencil. Blend and discard are irrelevant:
    /// a fragment that fails the depth test writes nothing either way.
    fn hiz_rejectable(&self) -> bool {
        self.cache.is_some()
            && self.ctx.has_depth
            && !self.ctx.state.stencil.enabled
            && !self.ctx.frag_depth
            && self.ctx.state.depth.test_enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
    }

    /// True when every binned triangle is conservatively behind `hiz` over the 8x8 blocks
    /// its clipped tile box touches, so no fragment of the tile can pass the depth test.
    fn bin_occluded(&self, bin: &[u32], tris: &[PreparedTri], tile: Rect, hiz: &[f32; 16]) -> bool {
        let lequal = self.lequal;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            let x0 = tri.min[0].max(tile.x);
            let x1 = tri.max[0].min(tile.x + tile.w);
            let y0 = tri.min[1].max(tile.y);
            let y1 = tri.max[1].min(tile.y + tile.h);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            // Interpolated depth is a convex combination of the vertex depths, so the minimum
            // plus the polygon offset is a lower bound on every fragment this triangle writes.
            if !(tri.z.iter().all(|z| z.is_finite()) && tri.depth_bias.is_finite()) {
                return false;
            }
            let min_z = (tri.z[0].min(tri.z[1]).min(tri.z[2]) + tri.depth_bias).clamp(0.0, 1.0);
            let bx0 = ((x0 - tile.x) >> 3) as usize;
            let bx1 = ((x1 - 1 - tile.x) >> 3) as usize;
            let by0 = ((y0 - tile.y) >> 3) as usize;
            let by1 = ((y1 - 1 - tile.y) >> 3) as usize;
            for by in by0..=by1 {
                for bx in bx0..=bx1 {
                    if !hiz_rejects(min_z, hiz[((by << 2) | bx) & 15], lequal) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Keeps the target's persistent bound in step with the depth this tile stored. A
    /// `LESS`/`LEQUAL` draw can only lower depth, so a full-tile bound stays valid; any other
    /// depth function can raise it and must drop every overlapping grid tile's bound.
    fn persist_tile_hiz(&mut self, tile: Rect) {
        #[cfg(test)]
        let persistent = self.persistent_hiz;
        #[cfg(not(test))]
        let persistent = true;
        if !persistent {
            return;
        }
        let ctx = self.ctx;
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        let dirty = cache.dirty_depth != 0;
        let valid = cache.hiz_valid && cache.hiz_full;
        let blocks = cache.hiz_max;
        let tainted = self.hiz.tainted;
        let write_depth =
            ctx.state.depth.test_enabled && ctx.state.depth.write_mask && ctx.has_depth;
        if !dirty || !write_depth {
            return;
        }
        let monotone = matches!(
            ctx.state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal
        );
        // A non-finite depth stored as 1.0, or a depth function that can raise depth, can
        // exceed the bound this tile inherited, so both must drop the target's bound.
        if tainted || !monotone {
            self.invalidate_hiz_rect(tile);
            return;
        }
        // An off-grid tile cannot map to one persistent bound, but a depth-decreasing draw
        // never exceeds the bound the target already holds, so leaving it is sound.
        if !valid || (tile.x & (TILE_SIZE - 1)) != 0 || (tile.y & (TILE_SIZE - 1)) != 0 {
            return;
        }
        let tx = (tile.x / TILE_SIZE) as usize;
        let ty = (tile.y / TILE_SIZE) as usize;
        self.target.set_tile_hiz_max(tx, ty, blocks);
    }

    /// Drops every persistent bound whose grid tile overlaps the 32x32 draw `tile`.
    fn invalidate_hiz_rect(&mut self, tile: Rect) {
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        let x0 = tile.x.max(0);
        let y0 = tile.y.max(0);
        let x1 = (tile.x + tile.w).min(width);
        let y1 = (tile.y + tile.h).min(height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let tx0 = (x0 / TILE_SIZE) as usize;
        let tx1 = ((x1 - 1) / TILE_SIZE) as usize;
        let ty0 = (y0 / TILE_SIZE) as usize;
        let ty1 = ((y1 - 1) / TILE_SIZE) as usize;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                self.target.invalidate_tile_hiz(tx, ty);
            }
        }
    }

    /// Early-Z opaque loop over one tile's bin, monomorphized per depth func so `LESS`
    /// keeps its strict compare and only `LEQUAL` pays for the equal case.
    fn tile_bin_opaque_zless(&mut self, bin: &[u32], tris: &[PreparedTri], tile: Rect) {
        let lequal = self.lequal;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            if lequal {
                self.tile_tri_opaque_zless::<true>(tri, tile);
            } else {
                self.tile_tri_opaque_zless::<false>(tri, tile);
            }
        }
    }

    /// Tile-local color rows already loaded into the cache, or all rows without a cache.
    #[inline(always)]
    fn cache_loaded_color(&self) -> u32 {
        match self.cache.as_ref() {
            Some(cache) => cache.loaded_color,
            None => u32::MAX,
        }
    }

    /// Loads any of the requested tile-local color rows the cache has not loaded yet.
    #[inline(always)]
    fn ensure_color_rows(&mut self, row_mask: u32) {
        let missing = row_mask & !self.cache_loaded_color();
        if missing != 0 {
            self.load_color_rows_slow(missing);
        }
    }

    /// Cold path of `ensure_color_rows`: copies only the missing rows from the target.
    #[inline(never)]
    fn load_color_rows_slow(&mut self, missing: u32) {
        let loaded = {
            let Some(cache) = self.cache.as_mut() else {
                return;
            };
            load_color_rows(cache, self.target, *self.tile, missing)
        };
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        #[cfg(not(test))]
        {
            let _ = loaded;
        }
    }

    /// Loads this tile's touched rows into the L1 cache, when the cache is in use.
    fn load_tile_rows(&mut self, row_min: i32, row_max: i32, bin_len: usize) {
        let ctx = self.ctx;
        let tile = *self.tile;
        #[cfg(test)]
        let persistent = self.persistent_hiz;
        #[cfg(not(test))]
        let persistent = true;
        if let Some(cache) = self.cache.as_mut() {
            load_tile(
                cache,
                self.target,
                tile,
                ctx,
                row_min,
                row_max,
                bin_len,
                persistent,
            );
        }
        let write_depth = self.ctx.state.depth.test_enabled && self.ctx.state.depth.write_mask;
        // A discarded fragment writes no depth, so a full quad's `ok_bits` cannot prove
        // the block was overwritten; only non-discard draws may tighten the bound. Tracking
        // also runs without a bound, so a non-finite write can still taint the tile.
        self.hiz_track = write_depth && !self.ctx.uses_discard && self.cache.is_some();
    }

    /// Writes back only the touched rows of the planes this draw could have modified.
    fn store_tile_rows(&mut self, row_min: i32, row_max: i32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let written = match self.cache.as_mut() {
            Some(cache) => store_tile(cache, self.target, tile, ctx, row_min, row_max),
            None => 0,
        };
        #[cfg(test)]
        {
            self.store_rows_written += written;
        }
        #[cfg(not(test))]
        {
            let _ = written;
        }
    }

    #[inline(always)]
    fn test_px(&mut self, px: i32, py: i32, depth: f32, front: bool) -> bool {
        let ctx = self.ctx;
        let tile = *self.tile;
        if let Some(cache) = self.cache.as_mut() {
            let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
            test_pixel_cache(ctx, cache, idx, depth, front)
        } else {
            let idx = py as usize * self.target.width as usize + px as usize;
            test_pixel(ctx.state, self.target, idx, depth, front)
        }
    }

    #[inline(always)]
    fn test_px_cache(&mut self, px: i32, py: i32, depth: f32, front: bool) -> bool {
        let ctx = self.ctx;
        let tile = *self.tile;
        let Some(cache) = self.cache.as_mut() else {
            return false;
        };
        let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
        test_pixel_cache(ctx, cache, idx, depth, front)
    }

    /// Commits one scalar color output; the caller already loaded the color rows.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn commit_px_color(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache(ctx, cache, idx, depth, front, r, g, b, a, count);
        } else {
            write_pixel_one(
                ctx.state,
                self.target,
                idx,
                depth.to_bits(),
                front,
                r.to_bits(),
                g.to_bits(),
                b.to_bits(),
                a.to_bits(),
                count,
            );
        }
    }

    /// Commits up to four MRT outputs; the caller already loaded the color rows.
    #[inline(always)]
    fn commit_px_mrt(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        lane: usize,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if self.cache.is_some() {
            let (r, g, b, a) = batch_out_rgba(self.batch, 0, lane);
            self.commit_px_mrt_cached(px, py, depth, front, r, g, b, a, count);
        } else {
            write_pixel_mrt(
                ctx.state,
                self.target,
                idx,
                depth,
                front,
                self.batch,
                lane,
                count,
            );
        }
    }

    /// Cold cached-MRT commit; MRT draws bypass the tile cache in practice.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn commit_px_mrt_cached(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
        if ctx.cache.color && count != 0 {
            self.ensure_color_rows(row_mask(idx));
        }
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache(ctx, cache, idx, depth, front, r, g, b, a, count);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn commit_px_fast(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        color: [f32; 4],
        packed: [u8; 4],
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if cached && ctx.cache.color && count != 0 {
            self.ensure_color_rows(row_mask(idx));
        }
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache_fast(ctx, cache, idx, depth, front, color, packed, count);
        } else {
            write_pixel_one(
                ctx.state,
                self.target,
                idx,
                depth.to_bits(),
                front,
                color[0].to_bits(),
                color[1].to_bits(),
                color[2].to_bits(),
                color[3].to_bits(),
                count,
            );
        }
    }

    /// Marks the batch as spanning triangles when the previous triangle left quads queued.
    #[inline(always)]
    fn begin_tri(&mut self) {
        debug_assert_eq!(
            self.batch.vrs_stage_len, 0,
            "VRS stage must be flushed before a tri"
        );
        self.batch.multi_tri |= self.pending_len() > 0;
    }

    /// Walks one tile's bin, keeping coarse VRS for triangles that span most of a tile and
    /// the per-quad fast paths for the rest. A narrow triangle costs three helper lanes per
    /// super-quad, so shading it at full resolution is cheaper.
    fn run_vrs_tile(&mut self, bin: &[u32], tris: &[PreparedTri], tile: Rect) {
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            let x0 = tri.min[0].max(tile.x);
            let x1 = tri.max[0].min(tile.x + tile.w);
            let y0 = tri.min[1].max(tile.y);
            let y1 = tri.max[1].min(tile.y + tile.h);
            // One axis must span most of a tile: a small triangle fills few super-quads, so
            // its four helper lanes cost more than the per-quad walk it replaces.
            let wide = x1 - x0 >= VRS_COARSE_MIN
                && y1 - y0 >= VRS_COARSE_MIN
                && (x1 - x0 >= VRS_COARSE_SPAN || y1 - y0 >= VRS_COARSE_SPAN);
            if wide {
                if !self.vrs {
                    self.flush();
                    self.vrs = true;
                }
                TILE_WALK[usize::from(self.lequal)](self, tri, tile, 0);
            } else {
                if self.vrs {
                    self.flush();
                    self.vrs = false;
                }
                self.tile_tri_quad(tri, tile);
            }
        }
    }

    /// Per-quad dispatch for a draw whose VRS packing is currently off: the early-Z opaque
    /// walk, the untested sibling, or the early-Z walk with the fast blend flush.
    fn tile_tri_quad(&mut self, tri: &PreparedTri, tile: Rect) {
        let tested = self.ctx.state.depth.test_enabled;
        if self.fast_opaque || self.fast_opaque_discard {
            self.tile_tri_opaque_zless_any(tri, tile);
        } else if self.opaque_untested || !tested {
            self.tile_tri_opaque_untested(tri, tile);
        } else if self.blend_fast != BlendFastKind::None
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
        {
            self.tile_tri_opaque_zless_any(tri, tile);
        } else {
            self.tile_tri_generic(tri, tile);
        }
    }

    /// Monomorphizes the early-Z walk on the draw's depth func.
    #[inline(always)]
    fn tile_tri_opaque_zless_any(&mut self, tri: &PreparedTri, tile: Rect) {
        if self.lequal {
            self.tile_tri_opaque_zless::<true>(tri, tile);
        } else {
            self.tile_tri_opaque_zless::<false>(tri, tile);
        }
    }

    /// Covered interior super-quad with depth and SIMD early-Z: every sub-quad is inside the
    /// triangle box, so coverage is fixed and the four sub-quads share two row edge terms.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn vrs_eval_superquad_covered<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        sx: i32,
        sy: i32,
        lane_count: usize,
    ) -> bool {
        let bias = tri.depth_bias;
        let q = self.batch.vrs_quads;
        let mut any_ok = false;
        let ea0 = self.consts.ea[0];
        let ea2 = self.consts.ea[2];
        let inv_area = self.consts.inv_area;
        let zc = self.consts.zc;
        let xs_l = quad_xs(sx, &self.zless);
        let xs_r = quad_xs(sx + 2, &self.zless);
        let ys_t = quad_ys(sy, &self.zless);
        let ys_b = quad_ys(sy + 2, &self.zless);
        let eb0 = self.consts.eb[0];
        let ec0 = self.consts.ec[0];
        let row0_t = eb0.mul(ys_t).add(ec0);
        let row0_b = eb0.mul(ys_b).add(ec0);
        let eb2 = self.consts.eb[2];
        let ec2 = self.consts.ec[2];
        let row2_t = eb2.mul(ys_t).add(ec2);
        let row2_b = eb2.mul(ys_b).add(ec2);
        for lane in 0..lane_count {
            let odd_x = lane & 1 != 0;
            let bot_y = lane & 2 != 0;
            let qx = sx + ((lane as i32 & 1) << 1);
            let qy = sy + ((lane as i32 >> 1) << 1);
            let xs = if odd_x { xs_r } else { xs_l };
            let ey0 = if bot_y { row0_b } else { row0_t };
            let ey2 = if bot_y { row2_b } else { row2_t };
            let e0 = xs.mul(ea0).add(ey0);
            let e2 = xs.mul(ea2).add(ey2);
            let w2 = e0.mul(inv_area);
            let w1 = e2.mul(inv_area);
            let w1s = w1.to_f32s();
            let c1c = (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25;
            let w2s = w2.to_f32s();
            let c2c = (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25;
            let z = interp_depth_lane(&zc, w1, w2, bias);
            let at = (q + lane) & (VRS_QUADS - 1);
            self.batch.vrs_pos[at] = pack_vrs_origin(qx, qy);
            self.batch.vrs_depth[at] = z;
            let zl = sanitize_depth_lane(z);
            let cur = self.load_depth_quad_interior(qx, qy);
            let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
            let ok_bits = pass.bitmask();
            self.batch.vrs_mask[at] = 0x0F | ((ok_bits as u16 & 0xFF) << 8);
            if ok_bits != 0 {
                self.batch.vrs_rows |= quad_row_mask(qy, self.tile.y, ok_bits);
                any_ok = true;
            }
            self.batch.vrs_c1[lane] = c1c;
            self.batch.vrs_c2[lane] = c2c;
        }
        any_ok
    }

    /// Evaluates the four 2x2 sub-quads of one 4x4 super-quad into its VRS batch slots.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn vrs_eval_superquad<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        sx: i32,
        sy: i32,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        flags: u32,
        lane_count: usize,
    ) -> bool {
        // Bit 0 covered, bit 1 needs_z, bit 2 has_pixel_test, bit 3 simd_z, bit 5 front,
        // bit 6 interior (every sub-quad lies inside the clipped box).
        let covered = flags & 1 != 0;
        let needs_z = flags & 2 != 0;
        let has_pixel_test = flags & 4 != 0;
        let simd_z = flags & 8 != 0;
        let front = flags & 32 != 0;
        let interior = flags & 64 != 0;
        let bias = tri.depth_bias;
        let q = self.batch.vrs_quads;
        let scalar_test = has_pixel_test && !simd_z;
        let mut any_ok = false;
        let ea0 = self.consts.ea[0];
        let ea2 = self.consts.ea[2];
        let eb0 = self.consts.eb[0];
        let eb2 = self.consts.eb[2];
        let ec0 = self.consts.ec[0];
        let ec2 = self.consts.ec[2];
        let inv_area = self.consts.inv_area;
        for lane in 0..lane_count {
            let qx = sx + ((lane as i32 & 1) << 1);
            let qy = sy + ((lane as i32 >> 1) << 1);
            #[cfg(test)]
            {
                self.vrs_sub_quads += 1;
            }
            let xs = quad_xs(qx, &self.zless);
            let ys = quad_ys(qy, &self.zless);
            let e0 = xs.mul(ea0).add(eb0.mul(ys).add(ec0));
            let e2 = xs.mul(ea2).add(eb2.mul(ys).add(ec2));
            let mut cov_bits = if covered {
                0xF
            } else {
                let e1 = xs
                    .mul(self.consts.ea[1])
                    .add(self.consts.eb[1].mul(ys).add(self.consts.ec[1]));
                e0.ge(self.consts.eth[0])
                    .and(e1.ge(self.consts.eth[1]))
                    .and(e2.ge(self.consts.eth[2]))
                    .bitmask()
            };
            if cov_bits != 0 && !interior {
                if qx < x0 {
                    cov_bits &= !0b0101;
                }
                if qx + 1 >= x1 {
                    cov_bits &= !0b1010;
                }
                if qy < y0 {
                    cov_bits &= !0b0011;
                }
                if qy + 1 >= y1 {
                    cov_bits &= !0b1100;
                }
            }
            // Helper lanes (`cov_bits == 0`) keep the quad centre so the coarse derivative stencil
            // stays affine; partially covered quads sample a covered pixel to avoid extrapolating
            // curved normals outside thin triangles.
            let w2 = e0.mul(inv_area);
            let w1 = e2.mul(inv_area);
            let w1s = w1.to_f32s();
            let w2s = w2.to_f32s();
            let (c1c, c2c) = if cov_bits == 0xF || cov_bits == 0 {
                (
                    (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25,
                    (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25,
                )
            } else {
                match (cov_bits.trailing_zeros() as usize) & 3 {
                    0 => (w1s[0], w2s[0]),
                    1 => (w1s[1], w2s[1]),
                    2 => (w1s[2], w2s[2]),
                    _ => (w1s[3], w2s[3]),
                }
            };
            let z = if needs_z {
                interp_depth_lane(&self.consts.zc, w1, w2, bias)
            } else {
                Lane4::zero()
            };
            let at = (q + lane) & (VRS_QUADS - 1);
            self.batch.vrs_pos[at] = pack_vrs_origin(qx, qy);
            self.batch.vrs_depth[at] = z;
            let ok_bits = if !scalar_test && cov_bits != 0 && has_pixel_test {
                let zl = sanitize_depth_lane(z);
                let cur = self.load_depth_quad(qx, qy);
                let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
                cov_bits & pass.bitmask()
            } else {
                cov_bits
            };
            self.batch.vrs_mask[at] = (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
            if ok_bits != 0 {
                self.batch.vrs_rows |= quad_row_mask(qy, self.tile.y, ok_bits);
            }
            if !scalar_test && ok_bits != 0 {
                any_ok = true;
            }
            self.batch.vrs_c1[lane] = c1c;
            self.batch.vrs_c2[lane] = c2c;
        }
        if scalar_test {
            any_ok |= self.vrs_sub_scalar_tests(q, lane_count, front);
        }
        any_ok
    }

    /// Scalar early-Z pass over a coarse-VRS group when SIMD depth cannot run.
    #[cold]
    #[inline(never)]
    fn vrs_sub_scalar_tests(&mut self, q: usize, lane_count: usize, front: bool) -> bool {
        let mut any_ok = false;
        for lane in 0..lane_count {
            let at = (q + lane) & (VRS_QUADS - 1);
            let pair = self.batch.vrs_mask[at];
            let cov = u32::from(pair & 0xFF);
            let ok = if cov != 0 {
                let [qx, qy] = unpack_vrs_origin(self.batch.vrs_pos[at]);
                let zs = self.batch.vrs_depth[at].to_f32s();
                self.vrs_sub_scalar_test(qx, qy, cov, zs[0], zs[1], zs[2], zs[3], front)
            } else {
                0
            };
            self.batch.vrs_mask[at] = (pair & 0xFF) | ((ok as u16 & 0xFF) << 8);
            if ok != 0 {
                any_ok = true;
            }
        }
        any_ok
    }

    /// True when any queued VRS quad starts at one of a 4x4 super-quad's four sub-quad origins.
    #[inline(always)]
    fn vrs_has_superquad(&self, sx: i32, sy: i32) -> bool {
        let queued = self.batch.vrs_quads.min(VRS_QUADS);
        let (sx1, sy1) = (sx + 2, sy + 2);
        self.batch.vrs_pos[..queued].iter().any(|&p| {
            let [x, y] = unpack_vrs_origin(p);
            (x == sx || x == sx1) && (y == sy || y == sy1)
        })
    }

    /// Coarse VRS coverage: walks 4x4 super-quads, runs full-resolution edges and early-Z on
    /// the four 2x2 sub-quads, and pushes all four centres into one `Lane4` group so an
    /// implicit texture LOD sees 2-pixel lane spacing. Empty super-quads are skipped whole.
    #[inline(never)]
    fn tile_tri_vrs_coarse(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let front = tri.front_facing;
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let needs_z =
            self.ctx.needs_depth || self.ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        let has_pixel_test = self.ctx.has_pixel_test;
        let simd_z = self.cache.is_some()
            && self.ctx.has_depth
            && self.ctx.state.depth.test_enabled
            && !self.ctx.state.stencil.enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let lequal = self.lequal;
        // A box whose four corner samples all pass every fill rule needs no per-sub-quad
        // edge compare: coverage is the bounds mask alone.
        let edges = tri.edges();
        self.consts.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.consts.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.consts.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.consts.eth = edge_thresholds(&edges);
        self.consts.zc = tri_lane(tri.z);
        self.consts.inv_area = Lane4::splat_f32(tri.inv_area);
        let covered = box_interior(tri, x0, y0, x1, y1);
        let flags = u32::from(covered)
            | (u32::from(needs_z) << 1)
            | (u32::from(has_pixel_test) << 2)
            | (u32::from(simd_z) << 3)
            | (u32::from(front) << 5);
        // A covered, untested, affine draw needs no sub-quad edge or weight math: the
        // varying value is a plane in the super-quad centre coordinates.
        let direct_affine = covered && !needs_z && !has_pixel_test && tri.inv_inv_w > 0.0;
        #[cfg(test)]
        let direct_affine = direct_affine && !self.force_vrs_generic;
        if direct_affine {
            if self.batch.vrs_quads > 0 || self.batch.multi_tri {
                self.flush();
            }
            if stride != 0 {
                let scale = tri.inv_area * tri.inv_inv_w;
                let Batch {
                    affine_base,
                    affine_dx,
                    affine_dy,
                    ..
                } = &mut *self.batch;
                for (i, v) in src.chunks_exact(3).take(stride).enumerate() {
                    let [a, d1, d2] = v else { continue };
                    let s1 = *d1 * scale;
                    let s2 = *d2 * scale;
                    affine_dx[i] = s1 * edges[2].a + s2 * edges[0].a;
                    affine_dy[i] = s1 * edges[2].b + s2 * edges[0].b;
                    affine_base[i] = *a + s1 * edges[2].c + s2 * edges[0].c;
                }
            }
        }
        // Runtime-derived 4 keeps the sub-quad loop rolled instead of unrolling.
        let lane_count = 4usize.min(self.ctx.vary_stride.wrapping_add(4));
        let skip_blocks = self.hiz_skip_mask_any(tri);
        let mut sy = y0 & !3;
        while sy < y1 {
            if direct_affine && stride != 0 {
                let y_top = sy as f32 + 1.0;
                let y_bot = sy as f32 + 3.0;
                let Batch {
                    affine_row,
                    affine_base,
                    affine_dy,
                    ..
                } = &mut *self.batch;
                for i in 0..stride {
                    let top = affine_base[i] + affine_dy[i] * y_top;
                    let bot = affine_base[i] + affine_dy[i] * y_bot;
                    affine_row[i] = Lane4::from_f32s(top, top, bot, bot);
                }
            }
            let mut sx = x0 & !3;
            while sx < x1 {
                // An 8x8 block holds four super-quads, and a 4-pixel-aligned super-quad lies
                // inside one block, so a rejected block skips the whole group.
                if skip_blocks != 0 {
                    let lx = sx - tile.x;
                    let ly = sy - tile.y;
                    if lx >= 0
                        && ly >= 0
                        && (lx & 3) == 0
                        && (ly & 3) == 0
                        && skip_blocks & (1 << hiz_block(sx, sy, tile)) != 0
                    {
                        #[cfg(test)]
                        if let Some(cache) = self.cache.as_mut() {
                            cache.hiz_skips += 1;
                        }
                        sx += 4;
                        continue;
                    }
                }
                // The four sub-quads must share one `Lane4`, so flush before starting a group
                // when order or front-facing changed rather than between its lanes.
                let pending = self.batch.vrs_quads;
                if pending > 0
                    && (pending + 4 > VRS_QUADS
                        || front != self.batch.front
                        || (self.batch.multi_tri && self.vrs_has_superquad(sx, sy)))
                {
                    self.flush();
                }
                let interior = sx >= x0 && sx + 4 <= x1 && sy >= y0 && sy + 4 <= y1;
                if direct_affine && interior {
                    let mut q = self.batch.vrs_quads;
                    if q + 4 > VRS_QUADS {
                        self.flush();
                        q = 0;
                    }
                    if q == 0 {
                        self.batch.front = front;
                    }
                    let slot = (q >> 2) & QUAD_MASK;
                    let xs_centers = Lane4::from_f32s(
                        (sx + 1) as f32,
                        (sx + 3) as f32,
                        (sx + 1) as f32,
                        (sx + 3) as f32,
                    );
                    {
                        let Batch {
                            fs_in,
                            vrs_pos,
                            vrs_mask,
                            affine_row,
                            affine_dx,
                            cov,
                            early_ok,
                            ..
                        } = &mut *self.batch;
                        for lane in 0..4 {
                            let qx = sx + ((lane as i32 & 1) << 1);
                            let qy = sy + ((lane as i32 >> 1) << 1);
                            let at = (q + lane) & (VRS_QUADS - 1);
                            vrs_pos[at] = pack_vrs_origin(qx, qy);
                            vrs_mask[at] = 0x0F0F;
                        }
                        let bits = 0xFu32 << q;
                        *cov |= bits;
                        *early_ok |= bits;
                        if stride != 0 {
                            for i in 0..stride {
                                let dx = Lane4::splat_f32(affine_dx[i]);
                                let row_base = affine_row[i];
                                let Some(out) = fs_in.get_mut(i) else {
                                    continue;
                                };
                                out.0[slot] = row_base.add(dx.mul(xs_centers));
                            }
                        }
                    }
                    self.batch.vrs_quads = q + 4;
                    self.batch.vrs_rows |=
                        quad_row_mask(sy, tile.y, 0xF) | quad_row_mask(sy + 2, tile.y, 0xF);
                    #[cfg(test)]
                    {
                        self.vrs_quads_pushed += 4;
                        self.vrs_sub_quads += lane_count;
                        self.direct_affine_quads += 4;
                    }
                    if self.batch.vrs_quads == VRS_QUADS {
                        self.flush();
                    }
                    sx += 4;
                    continue;
                }
                let flags = flags | (u32::from(interior) << 6);
                let code = usize::from(lequal);
                let any_ok = if covered && interior && needs_z && has_pixel_test && simd_z {
                    VRS_EVAL_COVERED[code](self, tri, sx, sy, lane_count)
                } else {
                    VRS_EVAL[code](self, tri, sx, sy, x0, y0, x1, y1, flags, lane_count)
                };
                if !any_ok {
                    sx += 4;
                    continue;
                }
                let bc1 = Lane4::from_f32s(
                    self.batch.vrs_c1[0],
                    self.batch.vrs_c1[1],
                    self.batch.vrs_c1[2],
                    self.batch.vrs_c1[3],
                );
                let bc2 = Lane4::from_f32s(
                    self.batch.vrs_c2[0],
                    self.batch.vrs_c2[1],
                    self.batch.vrs_c2[2],
                    self.batch.vrs_c2[3],
                );
                self.push_vrs_group(tri, bc1, bc2, src);
                sx += 4;
            }
            sy += 4;
        }
    }

    /// Early-Z read-only depth walk (`EQUAL`/`GREATER`/`GEQUAL` with `depthMask(false)`):
    /// the SIMD compare runs before queueing, so occluded quads skip shading and the
    /// flush writes color only.
    #[inline(never)]
    fn tile_tri_read_only_zless<const CMP: u8>(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        zless_tri(&mut self.zless, tri, x0, y0, x1, y1);
        let covered = (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1);
        if covered {
            self.read_only_span::<true, CMP>(tri, x0, y0, x1, y1);
        } else {
            self.read_only_span::<false, CMP>(tri, x0, y0, x1, y1);
        }
        self.finish_staged_vrs(tri);
    }

    /// One clipped box of the read-only early-Z walk, row by row.
    #[inline(never)]
    fn read_only_span<const COVERED: bool, const CMP: u8>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let ea = self.zless.ea;
        let eth = self.zless.eth;
        let inv_area = self.zless.inv_area;
        let zc = self.zless.zc;
        let bias = self.zless.bias;
        let zero = self.zless.zero;
        let one = self.zless.one;
        let edges = tri.edges();
        let finite_depth = tri.z.iter().all(|z| z.is_finite())
            && bias.is_finite()
            && tri.inv_area.is_finite()
            && edges
                .iter()
                .all(|e| e.a.is_finite() && e.b.is_finite() && e.c.is_finite());
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let row_interior = qy >= y0 && qy + 1 < y1;
            let mut qx = x_start;
            while qx < x1 {
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                let (cov_bits, e0, e2) = if COVERED {
                    let mut cov = 0xF;
                    if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
                        if qx < bx0 {
                            cov &= !0b0101;
                        }
                        if qx + 1 >= bx1 {
                            cov &= !0b1010;
                        }
                        if qy < by0 {
                            cov &= !0b0011;
                        }
                        if qy + 1 >= by1 {
                            cov &= !0b1100;
                        }
                    }
                    if cov == 0 {
                        qx += 2;
                        continue;
                    }
                    let xs = quad_xs(qx, &self.zless);
                    let e0 = xs.mul(ea[0]).add(ey[0]);
                    let e2 = xs.mul(ea[2]).add(ey[2]);
                    (cov, e0, e2)
                } else {
                    let xs = quad_xs(qx, &self.zless);
                    let e0 = xs.mul(ea[0]).add(ey[0]);
                    let e1 = xs.mul(ea[1]).add(ey[1]);
                    let e2 = xs.mul(ea[2]).add(ey[2]);
                    let mut cov = e0
                        .ge(eth[0])
                        .and(e1.ge(eth[1]))
                        .and(e2.ge(eth[2]))
                        .bitmask();
                    if cov == 0 {
                        qx += 2;
                        continue;
                    }
                    if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
                        if qx < bx0 {
                            cov &= !0b0101;
                        }
                        if qx + 1 >= bx1 {
                            cov &= !0b1010;
                        }
                        if qy < by0 {
                            cov &= !0b0011;
                        }
                        if qy + 1 >= by1 {
                            cov &= !0b1100;
                        }
                    }
                    if cov == 0 {
                        qx += 2;
                        continue;
                    }
                    (cov, e0, e2)
                };
                let w2 = e0.mul(inv_area);
                let w1 = e2.mul(inv_area);
                let z = interp_depth_lane(&zc, w1, w2, bias);
                let cur = if interior {
                    self.load_depth_quad_cache_interior(qx, qy)
                } else {
                    self.load_depth_quad_cache_boundary(qx, qy)
                };
                let zl = if finite_depth {
                    z.max(zero).min(one)
                } else {
                    sanitize_depth_lane(z)
                };
                let pass = if CMP == READ_ONLY_EQUAL {
                    zl.eq(cur)
                } else if CMP == READ_ONLY_GREATER {
                    zl.gt(cur)
                } else {
                    zl.ge(cur)
                };
                let ok_bits = cov_bits & pass.bitmask();
                if ok_bits != 0 {
                    #[cfg(test)]
                    {
                        self.read_only_zless_quads += 1;
                    }
                    if self.vrs {
                        self.push_vrs_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
                    } else {
                        self.queue_fine_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
                    }
                }
                qx += 2;
            }
            qy += 2;
        }
    }

    /// Depth-only fast rasterizer: SIMD early-Z test, direct depth tile writes, and Hi-Z
    /// block coverage tracking with no `fs_in` interpolation or fragment shading.
    #[inline(never)]
    fn tile_tri_depth_only<const LEQUAL: bool>(&mut self, tri: &PreparedTri, tile: Rect) {
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        zless_tri(&mut self.zless, tri, x0, y0, x1, y1);
        let covered = (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1);
        if covered {
            self.depth_only_span::<LEQUAL, true>(tri, x0, y0, x1, y1);
        } else {
            self.depth_only_span::<LEQUAL, false>(tri, x0, y0, x1, y1);
        }
        self.tighten_hiz(tri);
    }

    /// One clipped box of the depth-only walk, with the same 8x8 Hi-Z block skips as
    /// the early-Z opaque walk.
    #[inline(never)]
    fn depth_only_span<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let tile = *self.tile;
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        let bx0 = ((x0 - tile.x) >> 3) as u32;
        let bx1 = ((x1 - 1 - tile.x) >> 3) as u32;
        let x_blocks = ((1u16 << (bx1 - bx0 + 1)) - 1) << bx0;
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ly = qy - tile.y;
            if skip_blocks != 0 && (ly as u32) < TILE_SIZE as u32 && (ly & 7) == 0 {
                let by = (ly >> 3) as u32;
                let row = x_blocks << (by << 2);
                if skip_blocks & row == row {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        let rows = ((y1.min(qy + 8) - qy + 1) / 2) as usize;
                        let cols = ((x1 - x_start + 1) / 2) as usize;
                        cache.hiz_skips += rows * cols;
                    }
                    qy += 8;
                    continue;
                }
            }
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let row_interior = qy >= y0 && qy + 1 < y1;
            let mut qx = x_start;
            while qx < x1 {
                let lx = qx - tile.x;
                if skip_blocks != 0
                    && (lx & 7) != 7
                    && (ly & 7) != 7
                    && skip_blocks & (1 << hiz_block_local(lx, ly)) != 0
                {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        cache.hiz_skips += 1;
                    }
                    qx += 2;
                    continue;
                }
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                self.depth_only_quad::<LEQUAL, COVERED>(qx, qy, interior);
                qx += 2;
            }
            qy += 2;
        }
    }

    /// One depth-only quad: coverage, depth compare, and a direct write of the passing lanes.
    #[inline(never)]
    fn depth_only_quad<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        qx: i32,
        qy: i32,
        interior: bool,
    ) {
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        let (cov_bits, e0, e2) = if COVERED {
            let mut cov = 0xF;
            if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
                if qx < bx0 {
                    cov &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov &= !0b1010;
                }
                if qy < by0 {
                    cov &= !0b0011;
                }
                if qy + 1 >= by1 {
                    cov &= !0b1100;
                }
            }
            if cov == 0 {
                return;
            }
            let xs = quad_xs(qx, &self.zless);
            let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
            let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
            (cov, e0, e2)
        } else {
            let xs = quad_xs(qx, &self.zless);
            let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
            let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
            let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
            let mut cov = e0
                .ge(self.zless.eth[0])
                .and(e1.ge(self.zless.eth[1]))
                .and(e2.ge(self.zless.eth[2]))
                .bitmask();
            if cov == 0 {
                return;
            }
            if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
                if qx < bx0 {
                    cov &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov &= !0b1010;
                }
                if qy < by0 {
                    cov &= !0b0011;
                }
                if qy + 1 >= by1 {
                    cov &= !0b1100;
                }
            }
            if cov == 0 {
                return;
            }
            (cov, e0, e2)
        };
        let inv_area = self.zless.inv_area;
        let w2 = e0.mul(inv_area);
        let w1 = e2.mul(inv_area);
        let z = interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias);
        let zl = sanitize_depth_lane(z);
        let cur = self.load_depth_quad(qx, qy);
        let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
        let ok_bits = cov_bits & pass.bitmask();
        if ok_bits == 0 {
            return;
        }
        let tile = *self.tile;
        let base = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
        let at1 = (base + 1) & TILE_MASK;
        let at2 = (base + TILE_STRIDE) & TILE_MASK;
        let at3 = (at2 + 1) & TILE_MASK;
        let zs = zl.to_f32s();
        {
            let Some(cache) = self.cache.as_mut() else {
                return;
            };
            if ok_bits == 0xF {
                cache.depth[base] = zs[0];
                cache.depth[at1] = zs[1];
                cache.depth[at2] = zs[2];
                cache.depth[at3] = zs[3];
                cache.dirty_depth |= row_mask(base) | row_mask(at2);
            } else {
                if ok_bits & 1 != 0 {
                    cache.depth[base] = zs[0];
                    cache.dirty_depth |= row_mask(base);
                }
                if ok_bits & 2 != 0 {
                    cache.depth[at1] = zs[1];
                    cache.dirty_depth |= row_mask(at1);
                }
                if ok_bits & 4 != 0 {
                    cache.depth[at2] = zs[2];
                    cache.dirty_depth |= row_mask(at2);
                }
                if ok_bits & 8 != 0 {
                    cache.depth[at3] = zs[3];
                    cache.dirty_depth |= row_mask(at3);
                }
            }
        }
        if self.hiz_track {
            self.note_hiz_written(qx, qy, ok_bits);
        }
    }

    #[inline(never)]
    fn tile_tri_generic(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let edges = tri.edges();
        self.zless.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.zless.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.zless.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.zless.eth = edge_thresholds(&edges);
        if self.needs_z {
            self.zless.zc = tri_lane(tri.z);
        }
        let const_inv_inv_w = tri_const_inv_inv_w(tri.inv_w);
        self.zless.const_inv_inv_w = const_inv_inv_w;
        if const_inv_inv_w.is_some() {
            self.zless.inv_w = Lane4::splat_f32(tri.inv_w[0]);
        } else {
            self.zless.iwc = tri_lane(tri.inv_w);
        }
        if !self.quad_skip_weights {
            self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        }
        self.zless.x0 = x0;
        self.zless.y0 = y0;
        self.zless.x1 = x1;
        self.zless.y1 = y1;
        // Sample points are half-integers, so building them from the scalar origin is
        // exact and keeps no vector live across the per-quad call or loop stack checks.
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            // Hoist `b*y + c` once per scanline; `a*x + ey` stays bit-exact per quad.
            compute_zless_ey(&mut self.zless, qy);
            let row_interior = qy >= y0 && qy + 1 < y1;
            let mut qx = x_start;
            while qx < x1 {
                let xs = Lane4::from_f32s(
                    qx as f32 + 0.5,
                    qx as f32 + 1.5,
                    qx as f32 + 0.5,
                    qx as f32 + 1.5,
                );
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                self.quad(tri, qx, qy, xs, src, interior);
                qx += 2;
            }
            qy += 2;
        }
        self.finish_staged_vrs(tri);
    }

    #[inline(never)]
    fn quad(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        xs: Lane4,
        src: &[f32],
        interior: bool,
    ) {
        let ctx = self.ctx;
        let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
        let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let c0 = e0.ge(self.zless.eth[0]);
        let c1 = e1.ge(self.zless.eth[1]);
        let c2 = e2.ge(self.zless.eth[2]);
        let cov = c0.and(c1).and(c2);
        let mut cov_bits = cov.bitmask();
        if cov_bits == 0 {
            return;
        }
        if !interior {
            // Only quads straddling the triangle bounds need the per-edge lane mask.
            let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
            if qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1 {
                if qx < bx0 {
                    cov_bits &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov_bits &= !0b1010;
                }
                if qy < by0 {
                    cov_bits &= !0b0011;
                }
                if qy + 1 >= by1 {
                    cov_bits &= !0b1100;
                }
            }
            if cov_bits == 0 {
                return;
            }
        }
        let path_a = self.quad_path_a;
        let generic = self.quad_generic;
        let needs_z = self.needs_z;
        let skip_weights = self.quad_skip_weights;
        let (w1, w2, z) = if skip_weights {
            (Lane4::zero(), Lane4::zero(), Lane4::zero())
        } else {
            let inv_area = self.zless.inv_area;
            // `e[i]` is the edge opposite vertex `i + 2`, so rotate to per-vertex weights.
            let w1 = e2.mul(inv_area);
            let w2 = e0.mul(inv_area);
            let z = if needs_z {
                interp_depth_lane(&self.zless.zc, w1, w2, tri.depth_bias)
            } else {
                Lane4::zero()
            };
            (w1, w2, z)
        };
        // Flush before testing so a queued triangle's deferred writes land first.
        let pending_planes = ctx.uses_discard
            || (ctx.needs_depth && ctx.state.depth.write_mask)
            || (ctx.state.stencil.enabled && ctx.has_stencil && stencil_ops_write(ctx.state));
        if generic
            && (self.pending_full()
                || (self.pending_len() > 0
                    && (tri.front_facing != self.batch.front
                        || (pending_planes
                            && self.batch.multi_tri
                            && self.pending_has_quad(qx, qy)))))
        {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let mut ok_bits = 0u32;
        if !ctx.uses_discard {
            if ctx.has_pixel_test {
                let front = tri.front_facing;
                let stencil_on = ctx.state.stencil.enabled && ctx.has_stencil;
                let depth_on = ctx.needs_depth;
                let face = *stencil_face(ctx.state, front);
                let tile = *self.tile;
                let base = ((qy - tile.y) * TILE_SIZE + (qx - tile.x)) as usize & TILE_MASK;
                let at = [
                    base,
                    (base + 1) & TILE_MASK,
                    (base + TILE_STRIDE) & TILE_MASK,
                    (base + TILE_STRIDE + 1) & TILE_MASK,
                ];
                let zs = if depth_on {
                    sanitize_depth_lane(z).to_f32s()
                } else {
                    [0.0; 4]
                };
                if let Some(cache) = self.cache.as_mut() {
                    let fail_writes =
                        stencil_on && face.fail != StencilOp::Keep && face.write_mask != 0;
                    let zfail_writes =
                        stencil_on && face.zfail != StencilOp::Keep && face.write_mask != 0;
                    for i in 0..4 {
                        if cov_bits & (1 << i) == 0 {
                            continue;
                        }
                        let idx = at[i];
                        let mut pass = true;
                        if stencil_on {
                            let cur = cache.stencil[idx];
                            if !stencil_test(&face, cur) {
                                if fail_writes {
                                    cache.stencil[idx] = stencil_write(
                                        cur,
                                        face.fail.apply(cur, face.ref_val),
                                        face.write_mask,
                                    );
                                    cache.mark_stencil(idx);
                                }
                                pass = false;
                            }
                        }
                        if pass
                            && depth_on
                            && !ctx.state.depth.func.test_f32(zs[i], cache.depth[idx])
                        {
                            if zfail_writes {
                                let cur = cache.stencil[idx];
                                cache.stencil[idx] = stencil_write(
                                    cur,
                                    face.zfail.apply(cur, face.ref_val),
                                    face.write_mask,
                                );
                                cache.mark_stencil(idx);
                            }
                            pass = false;
                        }
                        if pass {
                            ok_bits |= 1 << i;
                        }
                    }
                } else {
                    let px = [qx, qx + 1, qx, qx + 1];
                    let py = [qy, qy, qy + 1, qy + 1];
                    let width = self.target.width as usize;
                    for i in 0..4 {
                        if cov_bits & (1 << i) == 0 {
                            continue;
                        }
                        let depth = sanitize_depth(zs[i]);
                        let idx = py[i] as usize * width + px[i] as usize;
                        if test_pixel(ctx.state, self.target, idx, depth, front) {
                            ok_bits |= 1 << i;
                        }
                    }
                }
                if ok_bits == 0 {
                    return;
                }
            } else {
                // With no depth or stencil test every covered lane trivially passes.
                ok_bits = cov_bits;
            }
        }
        if path_a {
            let zs = z.to_f32s();
            let px = [qx, qx + 1, qx, qx + 1];
            let py = [qy, qy, qy + 1, qy + 1];
            for i in 0..4 {
                if ok_bits & (1 << i) == 0 {
                    continue;
                }
                let depth = sanitize_depth(zs[i]);
                self.commit_px_color(px[i], py[i], depth, tri.front_facing, 0.0, 0.0, 0.0, 0.0, 0);
            }
            return;
        }
        if let Some(trivial) = ctx.fast_color {
            if self.native_kernel.is_none() {
                let zs = z.to_f32s();
                let px = [qx, qx + 1, qx, qx + 1];
                let py = [qy, qy, qy + 1, qy + 1];
                let iwc = tri_lane(tri.inv_w);
                self.fast_quad(tri, trivial, px, py, w1, w2, &iwc, &zs, ok_bits);
                return;
            }
        }
        if self.vrs {
            self.push_vrs_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        } else {
            self.queue_fine_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        }
    }

    /// Queues one generic (VM-shaded) quad into the current fine 16-lane fragment batch.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn queue_fine_quad(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        src: &[f32],
    ) {
        let const_inv_inv_w = self.zless.const_inv_inv_w;
        let q = self.batch.quads;
        debug_assert_eq!(
            self.batch.vrs_quads, 0,
            "a per-quad batch must not hold VRS slots"
        );
        if q == 0 {
            self.batch.front = tri.front_facing;
        }
        // `quads` is always below `QUADS_PER_BATCH` here, so the mask keeps the index in range.
        let ql = q & QUAD_MASK;
        if !self.queue_quad_slot(
            tri,
            qx,
            qy,
            cov_bits,
            ok_bits,
            w1,
            w2,
            z,
            ql,
            const_inv_inv_w,
            src,
        ) {
            return;
        }
        if self.hiz_track && ok_bits != 0 {
            self.note_hiz_written(qx, qy, ok_bits);
        }
        let next = q + 1;
        self.batch.quads = next;
        if next == QUADS_PER_BATCH {
            self.flush();
        }
    }

    /// Records the pixels of the quad at `(qx, qy)` that `ok_bits` says this triangle wrote.
    #[inline(never)]
    fn note_hiz_written(&mut self, qx: i32, qy: i32, ok_bits: u32) {
        let lx = qx - self.tile.x;
        let ly = qy - self.tile.y;
        let (cx, cy) = (lx & 7, ly & 7);
        // A quad on a block boundary writes into two blocks, so leave both bounds alone.
        if (lx | ly) < 0 || cx >= 7 || cy >= 7 {
            return;
        }
        let bit = (cy * 8 + cx) as u32;
        let q4 = ((ok_bits & 0b0011) | ((ok_bits & 0b1100) << 6)) as u64;
        let quad = q4 << bit;
        let b = ((((ly >> 3) << 2) | (lx >> 3)) as usize) & 15;
        self.hiz.written[b] |= quad;
        self.hiz.tri_blocks |= 1 << b;
    }

    /// Records every pixel of an axis-aligned rectangle the triangle fully covered.
    #[inline(always)]
    fn note_hiz_rect(
        written: &mut [u64; 16],
        tri_blocks: &mut u16,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let lx0 = (x0 - tile.x).clamp(0, TILE_SIZE);
        let lx1 = (x1 - tile.x).clamp(0, TILE_SIZE);
        let ly0 = (y0 - tile.y).clamp(0, TILE_SIZE);
        let ly1 = (y1 - tile.y).clamp(0, TILE_SIZE);
        if lx0 >= lx1 || ly0 >= ly1 {
            return;
        }
        for by in (ly0 >> 3)..=((ly1 - 1) >> 3) {
            let r0 = ly0.max(by << 3) - (by << 3);
            let r1 = ly1.min((by << 3) + 8) - (by << 3);
            for bx in (lx0 >> 3)..=((lx1 - 1) >> 3) {
                let c0 = lx0.max(bx << 3) - (bx << 3);
                let c1 = lx1.min((bx << 3) + 8) - (bx << 3);
                if c0 >= c1 || r0 >= r1 {
                    continue;
                }
                let width = c1 - c0;
                let row_bits = if width == 8 {
                    0xFFu64
                } else {
                    ((1u64 << width) - 1) << c0
                };
                let mut mask = 0u64;
                for r in r0..r1 {
                    mask |= row_bits << (r * 8);
                }
                let b = ((by << 2) | bx) as usize & 15;
                written[b] |= mask;
                *tri_blocks |= 1u16 << b;
            }
        }
    }

    /// Scalar early-Z fallback for one coarse-VRS sub-quad when SIMD depth cannot run.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn vrs_sub_scalar_test(
        &mut self,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        z0: f32,
        z1: f32,
        z2: f32,
        z3: f32,
        front: bool,
    ) -> u32 {
        let mut ok_bits = 0u32;
        if cov_bits & 1 != 0 && self.test_px_cache(qx, qy, sanitize_depth(z0), front) {
            ok_bits |= 1;
        }
        if cov_bits & 2 != 0 && self.test_px_cache(qx + 1, qy, sanitize_depth(z1), front) {
            ok_bits |= 2;
        }
        if cov_bits & 4 != 0 && self.test_px_cache(qx, qy + 1, sanitize_depth(z2), front) {
            ok_bits |= 4;
        }
        if cov_bits & 8 != 0 && self.test_px_cache(qx + 1, qy + 1, sanitize_depth(z3), front) {
            ok_bits |= 8;
        }
        ok_bits
    }

    /// Flushes staged 2x2 VRS quads into their shared `Lane4` slot with one vector
    /// interpolation per varying and one reciprocal divide. Partial slots preserve lanes
    /// written by an earlier triangle.
    #[inline(never)]
    fn finish_vrs_stage(&mut self, tri: &PreparedTri, src: &[f32]) {
        let len = self.batch.vrs_stage_len;
        if len == 0 {
            return;
        }
        let start = self.batch.vrs_stage_start;
        let slot = (start >> 2) & QUAD_MASK;
        let lo = start & 3;
        let hi = lo + len;
        let c1 = self.batch.vrs_stage_c1;
        let c2 = self.batch.vrs_stage_c2;
        let bc1 = Lane4::from_f32s(c1[0], c1[1], c1[2], c1[3]);
        let bc2 = Lane4::from_f32s(c2[0], c2[1], c2[2], c2[3]);
        let inv_inv_w_const = tri.inv_inv_w;
        let fast = if inv_inv_w_const > 0.0 {
            let inf = Lane4::splat_f32(f32::INFINITY);
            if bc1.add(bc2).abs().lt(inf).mask_all() {
                let inv_inv_w = Lane4::splat_f32(inv_inv_w_const);
                Some((bc1.mul(inv_inv_w), bc2.mul(inv_inv_w)))
            } else {
                None
            }
        } else {
            None
        };
        let (pw1, pw2) = match fast {
            Some(pair) => pair,
            None => {
                let iw = tri.inv_w;
                let raw_inv_w = Lane4::splat_f32(iw[0])
                    .add(bc1.mul(Lane4::splat_f32(iw[1] - iw[0])))
                    .add(bc2.mul(Lane4::splat_f32(iw[2] - iw[0])));
                // Non-positive reciprocals clamp, while NaN keeps its lane as the scalar check
                // did.
                let inv_w = Lane4::select(
                    raw_inv_w.le(Lane4::zero()),
                    Lane4::splat_f32(f32::MIN_POSITIVE),
                    raw_inv_w,
                );
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w))
            }
        };
        let zt = tri.z;
        let depth = Lane4::splat_f32(zt[0])
            .add(bc1.mul(Lane4::splat_f32(zt[1] - zt[0])))
            .add(bc2.mul(Lane4::splat_f32(zt[2] - zt[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        self.batch.vrs_stage_len = 0;
        if lo == 0 && len == 4 {
            for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
                let [a, d1, d2] = v else { continue };
                out.0[slot] = Lane4::splat_f32(*a)
                    .add(Lane4::splat_f32(*d1).mul(pw1))
                    .add(Lane4::splat_f32(*d2).mul(pw2));
            }
            self.batch.depth[slot] = depth;
            return;
        }
        let keep = Lane4::mask_from_bools([
            lo == 0 && hi > 0,
            lo <= 1 && hi > 1,
            lo <= 2 && hi > 2,
            lo <= 3 && hi > 3,
        ]);
        for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
            let [a, d1, d2] = v else { continue };
            let val = Lane4::splat_f32(*a)
                .add(Lane4::splat_f32(*d1).mul(pw1))
                .add(Lane4::splat_f32(*d2).mul(pw2));
            out.0[slot] = Lane4::select(keep, val, out.0[slot]);
        }
        self.batch.depth[slot] = Lane4::select(keep, depth, self.batch.depth[slot]);
    }

    /// Flushes any staged 2x2 VRS quads for `tri` from the draw's varying arena.
    #[inline(always)]
    fn finish_staged_vrs(&mut self, tri: &PreparedTri) {
        if self.batch.vrs_stage_len == 0 {
            return;
        }
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        if let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) {
            self.finish_vrs_stage(tri, src);
        }
    }

    /// Queues one 2x2 quad as a single centre sample in lane `q` of the 16-lane VRS batch.
    /// Coverage and depth stay full resolution: the four pixels and their own depths are
    /// recorded so the flush writes each one after the shader broadcasts the centre colour.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn push_vrs_quad(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        src: &[f32],
    ) {
        let q = self.batch.vrs_quads;
        debug_assert_eq!(
            self.batch.quads, 0,
            "a VRS batch must not hold per-quad slots"
        );
        if q == 0 {
            self.batch.front = tri.front_facing;
        }
        if q >= VRS_QUADS {
            return;
        }
        let lane = q & 3;
        debug_assert!(
            self.batch.vrs_stage_len == 0
                || (self.batch.vrs_stage_start & 3) + self.batch.vrs_stage_len == lane,
            "staged VRS lanes must stay aligned"
        );
        if self.batch.vrs_stage_len == 0 {
            self.batch.vrs_stage_start = q;
        }
        // Full-visibility quads shade at the centre; partial quads pick a visible pixel so thin
        // curved triangles do not extrapolate normals outside the triangle into specular spikes.
        let w1s = w1.to_f32s();
        let w2s = w2.to_f32s();
        let (c1, c2) = if ok_bits == 0xF {
            (
                (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25,
                (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25,
            )
        } else {
            match (ok_bits.trailing_zeros() as usize) & 3 {
                0 => (w1s[0], w2s[0]),
                1 => (w1s[1], w2s[1]),
                2 => (w1s[2], w2s[2]),
                _ => (w1s[3], w2s[3]),
            }
        };
        self.batch.vrs_stage_c1[lane] = c1;
        self.batch.vrs_stage_c2[lane] = c2;
        self.batch.vrs_stage_len += 1;
        // `gl_FragCoord` is excluded by the VRS gate, so no per-quad builtin needs packing.
        self.batch.vrs_pos[q] = pack_vrs_origin(qx, qy);
        self.batch.vrs_mask[q] = (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
        self.batch.vrs_rows |= quad_row_mask(qy, self.tile.y, ok_bits);
        if self.flush_write_depth {
            self.batch.vrs_depth[q] = z;
        }
        self.batch.cov |= 1 << q;
        let next = q + 1;
        self.batch.vrs_quads = next;
        #[cfg(test)]
        {
            self.vrs_quads_pushed += 1;
        }
        if lane == 3 {
            self.finish_vrs_stage(tri, src);
        }
        if next == VRS_QUADS {
            self.flush();
        }
    }

    /// Queues one whole 4x4 super-quad as a single `Lane4` group, interpolating all four
    /// centres with one vector expression per varying instead of four scalar lane writes.
    #[inline(never)]
    fn push_vrs_group(&mut self, tri: &PreparedTri, bc1: Lane4, bc2: Lane4, src: &[f32]) {
        let q = self.batch.vrs_quads;
        debug_assert_eq!(
            self.batch.quads, 0,
            "a VRS batch must not hold per-quad slots"
        );
        if q + 4 > VRS_QUADS {
            return;
        }
        if q == 0 {
            self.batch.front = tri.front_facing;
        }
        let slot = (q >> 2) & QUAD_MASK;
        let inv_inv_w_const = tri.inv_inv_w;
        let fast = if inv_inv_w_const > 0.0 {
            let inf = Lane4::splat_f32(f32::INFINITY);
            if bc1.add(bc2).abs().lt(inf).mask_all() {
                let inv_inv_w = Lane4::splat_f32(inv_inv_w_const);
                Some((bc1.mul(inv_inv_w), bc2.mul(inv_inv_w)))
            } else {
                None
            }
        } else {
            None
        };
        let (pw1, pw2) = match fast {
            Some(pair) => pair,
            None => {
                let iw = tri.inv_w;
                let raw_inv_w = Lane4::splat_f32(iw[0])
                    .add(bc1.mul(Lane4::splat_f32(iw[1] - iw[0])))
                    .add(bc2.mul(Lane4::splat_f32(iw[2] - iw[0])));
                // A non-positive reciprocal is clamped, while NaN keeps its own lane, as the
                // scalar `if inv_w <= 0.0` did.
                let inv_w = Lane4::select(
                    raw_inv_w.le(Lane4::zero()),
                    Lane4::splat_f32(f32::MIN_POSITIVE),
                    raw_inv_w,
                );
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w))
            }
        };
        for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
            let [a, d1, d2] = v else { continue };
            out.0[slot] = Lane4::splat_f32(*a)
                .add(Lane4::splat_f32(*d1).mul(pw1))
                .add(Lane4::splat_f32(*d2).mul(pw2));
        }
        let zt = tri.z;
        self.batch.depth[slot] = Lane4::splat_f32(zt[0])
            .add(bc1.mul(Lane4::splat_f32(zt[1] - zt[0])))
            .add(bc2.mul(Lane4::splat_f32(zt[2] - zt[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        self.batch.cov |= 0xF << (slot * 4);
        self.batch.early_ok |= 0xF << (slot * 4);
        self.batch.vrs_quads = q + 4;
        #[cfg(test)]
        {
            self.vrs_quads_pushed += 4;
        }
        if self.batch.vrs_quads == VRS_QUADS {
            self.flush();
        }
    }

    /// Quads queued in the current batch, whichever packing is active.
    #[inline(always)]
    fn pending_len(&self) -> usize {
        if self.vrs {
            self.batch.vrs_quads
        } else {
            self.batch.quads
        }
    }

    /// True when the current batch cannot take another quad.
    #[inline(always)]
    fn pending_full(&self) -> bool {
        if self.vrs {
            self.batch.vrs_quads == VRS_QUADS
        } else {
            self.batch.quads == QUADS_PER_BATCH
        }
    }

    /// True when a queued quad already starts at `(qx, qy)`, so a same-quad write must flush.
    #[inline(always)]
    fn pending_has_quad(&self, qx: i32, qy: i32) -> bool {
        if self.vrs {
            self.batch.vrs_has_quad(qx, qy)
        } else {
            self.batch.has_quad(qx, qy)
        }
    }

    /// Writes one quad into batch slot `ql`; the caller owns the batch count and flush.
    /// `const_inv_inv_w` is `1 / gl_FragCoord.w` when all three vertices share one
    /// reciprocal `w`, so the per-quad sum and divide are skipped exactly.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn queue_quad_slot(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        ql: usize,
        const_inv_inv_w: Option<Lane4>,
        src: &[f32],
    ) -> bool {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let need_inv_w = self.need_inv_w;
        let (inv_w, inv_inv_w) = if !need_inv_w {
            (self.zless.zero, self.zless.zero)
        } else {
            match const_inv_inv_w {
                Some(inv_inv_w) => (self.zless.inv_w, inv_inv_w),
                None => {
                    let iwc = &self.zless.iwc;
                    let mut inv_w = iwc[0].add(w1.mul(iwc[1])).add(w2.mul(iwc[2]));
                    if inv_w.le(self.zless.zero).mask_any() {
                        inv_w = inv_w.max(self.zless.min_pos);
                    }
                    // One reciprocal replaces `stride` divides; `mul` beats `div` on x86 and ARM64.
                    (inv_w, self.zless.one.div(inv_w))
                }
            }
        };
        // The arena stores `(v0, (v1-v0)*iw1, (v2-v0)*iw2)`, so `v0` is the only base term.
        let (pw1, pw2) = if need_inv_w && const_inv_inv_w.is_some() && tri.inv_w[0] == 1.0 {
            (w1, w2)
        } else {
            (w1.mul(inv_inv_w), w2.mul(inv_inv_w))
        };
        if self.batch.fs_in.len() < stride {
            return false;
        }
        let Some(src) = src.get(..stride * 3) else {
            return false;
        };
        let lane0 = ql * 4;
        self.batch.qx[ql] = qx;
        self.batch.qy[ql] = qy;
        self.batch.depth[ql] = z;
        let builtin_mask = ctx.builtin_mask;
        if builtin_mask & FRAG_COORD_W_MASK != 0 {
            self.batch.inv_w[ql] = inv_w;
        }
        if builtin_mask & FRAG_COORD_XY_MASK != 0 {
            let h = ctx.height;
            self.batch.frag_x[ql] = Lane4::from_f32s(
                qx as f32 + 0.5,
                qx as f32 + 1.5,
                qx as f32 + 0.5,
                qx as f32 + 1.5,
            );
            self.batch.frag_y[ql] = Lane4::from_f32s(
                h - (qy as f32 + 0.5),
                h - (qy as f32 + 0.5),
                h - ((qy + 1) as f32 + 0.5),
                h - ((qy + 1) as f32 + 0.5),
            );
        }
        for (out, v) in self.batch.fs_in.iter_mut().zip(src.chunks_exact(3)) {
            let [a, d1, d2] = v else { continue };
            out.0[ql] = Lane4::splat_f32(*a)
                .add(Lane4::splat_f32(*d1).mul(pw1))
                .add(Lane4::splat_f32(*d2).mul(pw2));
        }
        self.batch.cov |= cov_bits << lane0;
        self.batch.early_ok |= ok_bits << lane0;
        self.batch.quad_keys[ql] = quad_key(qx, qy);
        if ok_bits != 0 {
            self.batch.rows |= quad_row_mask(qy, self.tile.y, ok_bits);
        }
        true
    }

    /// Fills one batch slot from varying records the caller already split, so the
    /// full-tile strip loop pays no per-quad slice checks. Reads the per-triangle inverse-w
    /// constants from `self.zless` so the caller keeps no vector across the strip loop.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn queue_quad_slot_pre(
        &mut self,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        ql: usize,
        src: &[f32],
    ) {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let need_inv_w = self.need_inv_w;
        let (inv_w, inv_inv_w) = if !need_inv_w {
            (self.zless.zero, self.zless.zero)
        } else {
            match self.zless.const_inv_inv_w {
                Some(inv_inv_w) => (self.zless.inv_w, inv_inv_w),
                None => {
                    let mut inv_w = self.zless.iwc[0]
                        .add(w1.mul(self.zless.iwc[1]))
                        .add(w2.mul(self.zless.iwc[2]));
                    if inv_w.le(self.zless.zero).mask_any() {
                        inv_w = inv_w.max(self.zless.min_pos);
                    }
                    (inv_w, self.zless.one.div(inv_w))
                }
            }
        };
        let pw1 = w1.mul(inv_inv_w);
        let pw2 = w2.mul(inv_inv_w);
        let lane0 = ql * 4;
        self.batch.qx[ql] = qx;
        self.batch.qy[ql] = qy;
        self.batch.depth[ql] = z;
        if ctx.builtin_mask & FRAG_COORD_W_MASK != 0 {
            self.batch.inv_w[ql] = inv_w;
        }
        let Some(src) = src.get(..stride * 3) else {
            return;
        };
        for (out, v) in self.batch.fs_in.iter_mut().zip(src.chunks_exact(3)) {
            let [a, d1, d2] = v else { continue };
            out.0[ql] = Lane4::splat_f32(*a)
                .add(Lane4::splat_f32(*d1).mul(pw1))
                .add(Lane4::splat_f32(*d2).mul(pw2));
        }
        if ctx.builtin_mask & FRAG_COORD_XY_MASK != 0 {
            self.fill_frag_coords(qx, qy, ql);
        }
        self.batch.cov |= cov_bits << lane0;
        self.batch.early_ok |= ok_bits << lane0;
        self.batch.quad_keys[ql] = quad_key(qx, qy);
        self.batch.rows |= quad_row_mask(qy, self.tile.y, ok_bits);
    }

    /// Fills the `gl_FragCoord.xy` batch slots for one quad. Outlined so the strip keeps
    /// no coordinate constants live across its varying loops.
    #[inline(never)]
    fn fill_frag_coords(&mut self, qx: i32, qy: i32, ql: usize) {
        let mask = self.ctx.builtin_mask;
        if mask & (1 << builtin_id::FRAG_COORD_X) != 0 {
            let xs = quad_xs(qx, &self.zless);
            self.batch.frag_x[ql] = xs;
        }
        if mask & (1 << builtin_id::FRAG_COORD_Y) != 0 {
            let h = self.ctx.height;
            let ys = quad_ys(qy, &self.zless);
            self.batch.frag_y[ql] = Lane4::splat_f32(h).sub(ys);
        }
    }

    /// Fast path 1: depth-free solid fill or stencil-only mask, no VM or blend.
    #[inline(never)]
    fn tile_tri_solid_or_stencil(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
        if self.cache.is_none() {
            return;
        }
        #[cfg(test)]
        {
            self.solid_path_tiles += 1;
        }
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stencil_on = ctx.state.stencil.enabled && ctx.has_stencil;
        let packed = ctx.fast_packed;
        let write_color = ctx.writes_color;
        // Pure opaque solid fill of a provably interior box: fill whole rows directly.
        if let Some(px) = packed {
            if !stencil_on
                && !ctx.needs_depth
                && ctx.state.color_mask == [true; 4]
                && write_color
                && box_interior(tri, x0, y0, x1, y1)
            {
                let lx0 = (x0 - tile.x) as usize;
                let lx1 = (x1 - tile.x) as usize;
                let ly0 = (y0 - tile.y) as usize;
                let ly1 = (y1 - tile.y) as usize;
                let tw = (self.target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
                let rows = row_range_mask(ly0, ly1);
                let full_width = lx0 == 0 && lx1 == tw;
                if !full_width {
                    self.ensure_color_rows(rows);
                }
                let Some(cache) = self.cache.as_mut() else {
                    return;
                };
                if lx0 == 0 && lx1 == TILE_STRIDE && ly0 == 0 && ly1 == TILE_SIZE as usize {
                    cache.color.fill(px);
                } else {
                    for y in y0..y1 {
                        let row = (y - tile.y) as usize;
                        let dst = row * TILE_STRIDE;
                        if let Some(span) = cache.color.get_mut(dst + lx0..dst + lx1) {
                            span.fill(px);
                        }
                    }
                }
                cache.dirty_color |= rows;
                if full_width {
                    cache.loaded_color |= rows;
                }
                return;
            }
        }
        if write_color {
            let ly0 = (y0 - tile.y) as usize;
            let ly1 = (y1 - tile.y) as usize;
            self.ensure_color_rows(row_range_mask(ly0, ly1));
        }
        if stencil_on {
            // Stencil traffic is rare, so the tested walk lives in its own cold frame and
            // the common fill loop below keeps no call site.
            self.tile_tri_solid_stencil(tri, tile, x0, y0, x1, y1);
            return;
        }
        let edges = tri.edges();
        self.zless.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.zless.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.zless.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.zless.eth = edge_thresholds(&edges);
        if !write_color {
            return;
        }
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let front = tri.front_facing;
        // Sample points are half-integers, so adding 2.0 to them is exact: no edge drift.
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = x_start;
            let mut xs = quad_xs(qx, &self.zless);
            while qx < x1 {
                let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
                let c0v = e0.ge(self.zless.eth[0]);
                let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
                let c1v = e1.ge(self.zless.eth[1]);
                let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
                let cov = c0v.and(c1v).and(e2.ge(self.zless.eth[2]));
                let mut cov_bits = cov.bitmask();
                if cov_bits != 0 {
                    if qx < x0 || qx + 1 >= x1 || qy < y0 || qy + 1 >= y1 {
                        if qx < x0 {
                            cov_bits &= !0b0101;
                        }
                        if qx + 1 >= x1 {
                            cov_bits &= !0b1010;
                        }
                        if qy < y0 {
                            cov_bits &= !0b0011;
                        }
                        if qy + 1 >= y1 {
                            cov_bits &= !0b1100;
                        }
                    }
                    // A fully covered quad with no stencil is four identical packed stores.
                    if cov_bits == 0xF {
                        if let Some(packed) = packed {
                            let idx = ((qy - tile.y) as usize * TILE_STRIDE
                                + (qx - tile.x) as usize)
                                & TILE_MASK;
                            cache.color[idx] = packed;
                            cache.color[(idx + 1) & TILE_MASK] = packed;
                            cache.color[(idx + TILE_STRIDE) & TILE_MASK] = packed;
                            cache.color[(idx + TILE_STRIDE + 1) & TILE_MASK] = packed;
                            cache.mark_color_quad(idx);
                        }
                    } else {
                        solid_or_stencil_quad_slow(
                            cache,
                            ctx.state,
                            front,
                            qx,
                            qy,
                            tile,
                            cov_bits,
                            packed,
                            write_color,
                            false,
                            &mut self.zless,
                        );
                        // Rebuild the quad sample point so no vector stays live across the call.
                        xs = quad_xs(qx + 2, &self.zless);
                        qx += 2;
                        continue;
                    }
                }
                xs = xs.add(Lane4::splat_f32(2.0));
                qx += 2;
            }
            qy += 2;
        }
    }

    /// Stencil-tested solid walk, outlined so the common fill loop above stays a leaf.
    #[cold]
    #[inline(never)]
    fn tile_tri_solid_stencil(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let ctx = self.ctx;
        let packed = ctx.fast_packed;
        let write_color = ctx.writes_color;
        let front = tri.front_facing;
        let face = *stencil_face(ctx.state, front);
        let fast_replace = !write_color
            && face.func == CompareFunc::Always
            && face.zpass == StencilOp::Replace
            && face.write_mask == 0xFF;
        if fast_replace && box_interior(tri, x0, y0, x1, y1) {
            let Some(cache) = self.cache.as_mut() else {
                return;
            };
            let lx0 = (x0 - tile.x) as usize;
            let lx1 = (x1 - tile.x) as usize;
            let ly0 = (y0 - tile.y) as usize;
            let ly1 = (y1 - tile.y) as usize;
            if lx0 == 0 && lx1 == TILE_STRIDE {
                let start = ly0 * TILE_STRIDE;
                let end = ly1 * TILE_STRIDE;
                if let Some(span) = cache.stencil.get_mut(start..end) {
                    span.fill(face.ref_val);
                }
            } else {
                for y in y0..y1 {
                    let row = (y - tile.y) as usize;
                    let base = row * TILE_STRIDE;
                    if let Some(span) = cache.stencil.get_mut(base + lx0..base + lx1) {
                        span.fill(face.ref_val);
                    }
                }
            }
            cache.dirty_stencil |= row_range_mask(ly0, ly1);
            return;
        }
        let edges = tri.edges();
        self.zless.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.zless.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.zless.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.zless.eth = edge_thresholds(&edges);
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = x_start;
            let mut xs = quad_xs(qx, &self.zless);
            while qx < x1 {
                let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
                let c0v = e0.ge(self.zless.eth[0]);
                let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
                let c1v = e1.ge(self.zless.eth[1]);
                let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
                let cov = c0v.and(c1v).and(e2.ge(self.zless.eth[2]));
                let mut cov_bits = cov.bitmask();
                if cov_bits != 0 {
                    if qx < x0 || qx + 1 >= x1 || qy < y0 || qy + 1 >= y1 {
                        if qx < x0 {
                            cov_bits &= !0b0101;
                        }
                        if qx + 1 >= x1 {
                            cov_bits &= !0b1010;
                        }
                        if qy < y0 {
                            cov_bits &= !0b0011;
                        }
                        if qy + 1 >= y1 {
                            cov_bits &= !0b1100;
                        }
                    }
                    if cov_bits != 0 {
                        if fast_replace {
                            if cov_bits == 0xF {
                                let idx = ((qy - tile.y) as usize * TILE_STRIDE
                                    + (qx - tile.x) as usize)
                                    & TILE_MASK;
                                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                                cache.stencil[idx] = face.ref_val;
                                cache.stencil[(idx + 1) & TILE_MASK] = face.ref_val;
                                cache.stencil[at2] = face.ref_val;
                                cache.stencil[(at2 + 1) & TILE_MASK] = face.ref_val;
                                cache.dirty_stencil |= row_mask(idx) | row_mask(at2);
                            } else {
                                let mut m = cov_bits;
                                while m != 0 {
                                    let i = m.trailing_zeros() as usize;
                                    m &= m - 1;
                                    let px = qx + (i as i32 & 1);
                                    let py = qy + (i as i32 >> 1);
                                    let idx = ((py - tile.y) as usize * TILE_STRIDE
                                        + (px - tile.x) as usize)
                                        & TILE_MASK;
                                    cache.stencil[idx] = face.ref_val;
                                    cache.dirty_stencil |= row_mask(idx);
                                }
                            }
                            xs = xs.add(Lane4::splat_f32(2.0));
                            qx += 2;
                            continue;
                        }
                        solid_or_stencil_quad_slow(
                            cache,
                            ctx.state,
                            front,
                            qx,
                            qy,
                            tile,
                            cov_bits,
                            packed,
                            write_color,
                            true,
                            &mut self.zless,
                        );
                        // Rebuild the quad sample point so no vector stays live across the call.
                        xs = quad_xs(qx + 2, &self.zless);
                        qx += 2;
                        continue;
                    }
                }
                xs = xs.add(Lane4::splat_f32(2.0));
                qx += 2;
            }
            qy += 2;
        }
    }

    /// Fast path 2: SIMD early-Z for an opaque depth-tested shader, then batch shading.
    /// Cutout draws share the loop; only `flush` re-tests depth. `LEQUAL` is a const so
    /// `LESS` keeps its strict compare with no per-quad branch.
    #[inline(never)]
    fn tile_tri_opaque_zless<const LEQUAL: bool>(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // A box whose four corner samples all pass every fill rule needs no per-quad
        // edge compare; the tight loop below then writes coverage from the bounds mask.
        let interior = (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1);
        if self.opaque_const
            && ZLESS_CONST[usize::from(self.lequal)](self, tri, x0, y0, x1, y1, interior)
        {
            return;
        }
        let code =
            (usize::from(LEQUAL) << 2) | (usize::from(self.vrs) << 1) | usize::from(interior);
        ZLESS_SPANS[code](self, tri, x0, y0, x1, y1);
    }

    /// Constant-color opaque triangle: interior fill, span fill, or the regular early-Z walk.
    /// Outlined so the common non-constant draw keeps a small hot function.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_const<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        interior: bool,
    ) -> bool {
        let Some(px) = self.const_color_px(tri) else {
            return false;
        };
        if !tri.inv_area.is_finite() {
            return false;
        }
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        if self.pending_len() > 0 {
            self.flush();
        }
        let const_z = if tri.z[0] == tri.z[1] && tri.z[1] == tri.z[2] && tri.z[0].is_finite() {
            let zr = tri.z[0] + tri.depth_bias;
            zr.is_finite().then_some(zr.clamp(0.0, 1.0))
        } else {
            None
        };
        if interior && const_z.is_some() && skip_blocks == 0 {
            let z = const_z.unwrap_or(0.0);
            self.tile_const_z_interior::<LEQUAL>(tri, x0, y0, x1, y1, px, z.to_bits());
            return true;
        }
        let const_zraw = if tri.z[0] == tri.z[1] && tri.z[1] == tri.z[2] && tri.z[0].is_finite() {
            Some(tri.z[0] + tri.depth_bias)
        } else {
            None
        };
        if const_span_safe(tri) {
            match const_zraw {
                Some(_) => {
                    self.tile_const_color_span::<LEQUAL, true>(tri, x0, y0, x1, y1, px, skip_blocks)
                }
                None => self.tile_const_color_span::<LEQUAL, false>(
                    tri,
                    x0,
                    y0,
                    x1,
                    y1,
                    px,
                    skip_blocks,
                ),
            }
            return true;
        }
        false
    }

    /// Packs a triangle's constant opaque color, or `None` when the kernel or varyings vary.
    #[inline(always)]
    fn const_color_px(&self, tri: &PreparedTri) -> Option<[u8; 4]> {
        let ctx = self.ctx;
        if matches!(
            ctx.fast_color,
            Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
        ) {
            return ctx.fast_packed;
        }
        let NativeFragKernel::VaryingColor {
            slot,
            has_alpha,
            alpha_const,
        } = *self.native_kernel?
        else {
            return None;
        };
        if !tri
            .inv_w
            .iter()
            .all(|&w| w.is_finite() && w > 0.0 && (1.0 / w).is_finite())
        {
            return None;
        }
        let stride = ctx.vary_stride;
        let s = slot as usize;
        let need = if has_alpha { 4 } else { 3 };
        if s.checked_add(need)? > stride {
            return None;
        }
        let base = tri.vary_base;
        let len = stride.checked_mul(3)?;
        let src = self.vary.get(base..base.checked_add(len)?)?;
        let mut c = [0.0f32; 4];
        for i in 0..need {
            let at = 3 * (s + i);
            let v0 = *src.get(at)?;
            let d1 = *src.get(at + 1)?;
            let d2 = *src.get(at + 2)?;
            if d1 != 0.0 || d2 != 0.0 {
                return None;
            }
            c[i] = v0;
        }
        if !has_alpha {
            c[3] = alpha_const;
        }
        let mut px = pack_u8x4(c);
        if ctx.force_opaque_alpha {
            px[3] = 255;
        }
        Some(px)
    }

    /// Interior constant-depth constant-color fill: direct rows or 4-wide depth compare.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_const_z_interior<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        px: [u8; 4],
        z_bits: u32,
    ) {
        let z = f32::from_bits(z_bits);
        let tile = *self.tile;
        let lx0 = (x0 - tile.x) as usize;
        let lx1 = (x1 - tile.x) as usize;
        let ly0 = (y0 - tile.y) as usize;
        let ly1 = (y1 - tile.y) as usize;
        let rows = row_range_mask(ly0, ly1);
        let tw = (self.target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
        let full_width = lx0 == 0 && lx1 == tw;
        let clean = self
            .cache
            .as_ref()
            .is_some_and(|cache| cache.depth_clean && cache.dirty_depth == 0);
        let clear = self.target.clear_depth_val();
        let passes_clear = if LEQUAL { z <= clear } else { z < clear };
        if !(clean && passes_clear) {
            self.tile_const_z_interior_depth::<LEQUAL>(tri, x0, y0, x1, y1, px, z_bits);
            return;
        }
        #[cfg(test)]
        let mut loaded = 0usize;
        {
            let Raster {
                cache, target, hiz, ..
            } = self;
            let Some(cache) = cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut hiz.written;
            let hiz_blocks = &mut hiz.tri_blocks;
            let mut dirty_c = cache.dirty_color;
            let mut dirty_d = cache.dirty_depth;
            if !full_width {
                let missing = rows & !cache.loaded_color;
                if missing != 0 {
                    let n = load_color_rows(cache, target, tile, missing);
                    #[cfg(test)]
                    {
                        loaded += n;
                    }
                    #[cfg(not(test))]
                    let _ = n;
                }
            }
            if full_width && tw == TILE_STRIDE {
                let start = ly0 * TILE_STRIDE;
                let end = ly1 * TILE_STRIDE;
                if let Some(span) = cache.color.get_mut(start..end) {
                    span.fill(px);
                }
                if let Some(span) = cache.depth.get_mut(start..end) {
                    span.fill(z);
                }
            } else {
                for y in y0..y1 {
                    let row = (y - tile.y) as usize;
                    fill_color_depth_span(cache, row * TILE_STRIDE, lx0, lx1, px, z);
                }
            }
            dirty_c |= rows;
            dirty_d |= rows;
            if full_width {
                cache.loaded_color |= rows;
            }
            Self::note_hiz_rect(hiz_written, hiz_blocks, tile, x0, y0, x1, y1);
            cache.dirty_color = dirty_c;
            cache.dirty_depth = dirty_d;
        }
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        self.tighten_hiz(tri);
    }

    /// Depth-tested constant-depth interior fill, outlined so the clean path stays small.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_const_z_interior_depth<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        px: [u8; 4],
        z_bits: u32,
    ) {
        let z = f32::from_bits(z_bits);
        let tile = *self.tile;
        #[cfg(test)]
        let mut loaded = 0usize;
        {
            let Raster {
                cache, target, hiz, ..
            } = self;
            let Some(cache) = cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut hiz.written;
            let hiz_blocks = &mut hiz.tri_blocks;
            let mut dirty_c = cache.dirty_color;
            let mut dirty_d = cache.dirty_depth;
            for y in y0..y1 {
                let row = (y - tile.y) as usize;
                let row_bit = 1u32 << (row as u32 & 31);
                let mut row_pass = 0u32;
                let mut x = x0;
                let zl = Lane4::splat_f32(z);
                while x + 4 <= x1 {
                    let col = (x - tile.x) as usize;
                    let idx = (row * TILE_STRIDE + col) & TILE_MASK;
                    let cur = Lane4::from_f32s(
                        cache.depth[idx],
                        cache.depth[(idx + 1) & TILE_MASK],
                        cache.depth[(idx + 2) & TILE_MASK],
                        cache.depth[(idx + 3) & TILE_MASK],
                    );
                    let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
                    row_pass |= (pass.bitmask() & 0xF) << (col as u32);
                    x += 4;
                }
                while x < x1 {
                    let col = (x - tile.x) as usize;
                    let idx = (row * TILE_STRIDE + col) & TILE_MASK;
                    let pass = if LEQUAL {
                        z <= cache.depth[idx]
                    } else {
                        z < cache.depth[idx]
                    };
                    if pass {
                        row_pass |= 1u32 << (col as u32);
                    }
                    x += 1;
                }
                if row_pass == 0 {
                    continue;
                }
                if cache.loaded_color & row_bit == 0 {
                    let missing = row_bit & !cache.loaded_color;
                    if missing != 0 {
                        let n = load_color_rows(cache, target, tile, missing);
                        #[cfg(test)]
                        {
                            loaded += n;
                        }
                        #[cfg(not(test))]
                        let _ = n;
                    }
                }
                let mut m = row_pass;
                while m != 0 {
                    let lx = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let at = (row * TILE_STRIDE + lx) & TILE_MASK;
                    cache.color[at] = px;
                    cache.depth[at] = z;
                    let b = (((row >> 3) << 2) | (lx >> 3)) & 15;
                    let bit = (((row & 7) * 8 + (lx & 7)) as u32) & 63;
                    hiz_written[b] |= 1u64 << bit;
                    *hiz_blocks |= 1u16 << (b & 15);
                }
                dirty_c |= row_bit;
                dirty_d |= row_bit;
            }
            cache.dirty_color = dirty_c;
            cache.dirty_depth = dirty_d;
        }
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        self.tighten_hiz(tri);
    }

    /// Constant-color early-Z span with direct cache writes and no batch staging.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_const_color_span<const LEQUAL: bool, const CONST_Z: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        px: [u8; 4],
        skip_blocks: u16,
    ) {
        let tile = *self.tile;
        let clean_skip = CONST_Z && {
            let clean = self
                .cache
                .as_ref()
                .is_some_and(|cache| cache.depth_clean && cache.dirty_depth == 0);
            let clear = self.target.clear_depth_val();
            let zraw = tri.z[0] + tri.depth_bias;
            if !zraw.is_finite() || !clean {
                false
            } else {
                let zl = zraw.max(0.0).min(1.0);
                if LEQUAL {
                    zl <= clear
                } else {
                    zl < clear
                }
            }
        };
        #[cfg(test)]
        let mut loaded = 0usize;
        {
            let Raster {
                cache, target, hiz, ..
            } = self;
            let Some(cache) = cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut hiz.written;
            let hiz_blocks = &mut hiz.tri_blocks;
            let mut dirty_c = cache.dirty_color;
            let mut dirty_d = cache.dirty_depth;
            if clean_skip {
                let rows = row_range_mask((y0 - tile.y) as usize, (y1 - tile.y) as usize);
                let missing = rows & !cache.loaded_color;
                if missing != 0 {
                    let n = load_color_rows(cache, target, tile, missing);
                    #[cfg(test)]
                    {
                        loaded += n;
                    }
                    #[cfg(not(test))]
                    let _ = n;
                }
            }
            for py in y0..y1 {
                let ly = py - tile.y;
                let row_bit = 1u32 << (ly as u32 & 31);
                let mut lo = x0;
                let mut hi = x1;
                let mut edge = 0usize;
                while edge < 3 && lo < hi {
                    let span = clip_edge_pos(tri, edge, lo, hi, py);
                    lo = (span >> 32) as u32 as i32;
                    hi = span as u32 as i32;
                    edge += 1;
                }
                if lo >= hi {
                    continue;
                }
                let by = (ly >> 3) as u32;
                let bx0 = ((lo - tile.x) >> 3) as u32;
                let bx1 = ((hi - 1 - tile.x) >> 3) as u32;
                let row = ly as usize;
                let base = row * TILE_STRIDE;
                let shift = ((ly & 7) as u64) * 8;
                if clean_skip {
                    for bx in bx0..=bx1 {
                        let b = ((by << 2) | bx) as usize & 15;
                        if skip_blocks != 0 && skip_blocks & (1 << b) != 0 {
                            #[cfg(test)]
                            {
                                cache.hiz_skips += 1;
                            }
                            continue;
                        }
                        let block_x0 = tile.x + (bx as i32) * 8;
                        let seg_lo = lo.max(block_x0);
                        let seg_hi = hi.min(block_x0 + 8);
                        if seg_lo >= seg_hi {
                            continue;
                        }
                        let lx0 = (seg_lo - tile.x) as usize;
                        let lx1 = (seg_hi - tile.x) as usize;
                        let z_const = sanitize_depth(tri.z[0] + tri.depth_bias);
                        fill_color_depth_span(cache, base, lx0, lx1, px, z_const);
                        dirty_c |= row_bit;
                        dirty_d |= row_bit;
                        let c0 = (seg_lo - block_x0) as u64;
                        let width = (seg_hi - seg_lo) as u64;
                        let bits = ((1u64 << (width & 63)) - 1) << (c0 & 63);
                        hiz_written[b] |= bits << (shift & 63);
                        *hiz_blocks |= 1u16 << (b & 15);
                    }
                    continue;
                }
                let row_pass = if CONST_Z {
                    let z_const = sanitize_depth(tri.z[0] + tri.depth_bias);
                    let packed =
                        const_z_row_pass::<LEQUAL>(cache, tile, lo, hi, py, z_const, skip_blocks);
                    #[cfg(test)]
                    {
                        cache.hiz_skips += (packed >> 32) as usize;
                    }
                    packed as u32
                } else {
                    let mut row_pass = 0u32;
                    for bx in bx0..=bx1 {
                        let b = ((by << 2) | bx) as usize & 15;
                        if skip_blocks != 0 && skip_blocks & (1 << b) != 0 {
                            #[cfg(test)]
                            {
                                cache.hiz_skips += 1;
                            }
                            continue;
                        }
                        let block_x0 = tile.x + (bx as i32) * 8;
                        let seg_lo = lo.max(block_x0);
                        let seg_hi = hi.min(block_x0 + 8);
                        for px_x in seg_lo..seg_hi {
                            let lx = (px_x - tile.x) as usize;
                            let idx = (base + lx) & TILE_MASK;
                            let zl = const_sloped_z(tri, px_x, py);
                            let pass = if LEQUAL {
                                zl <= cache.depth[idx]
                            } else {
                                zl < cache.depth[idx]
                            };
                            if pass {
                                row_pass |= 1u32 << (lx & 31);
                            }
                        }
                    }
                    row_pass
                };
                if row_pass == 0 {
                    continue;
                }
                let missing = row_bit & !cache.loaded_color;
                if missing != 0 {
                    let n = load_color_rows(cache, target, tile, missing);
                    #[cfg(test)]
                    {
                        loaded += n;
                    }
                    #[cfg(not(test))]
                    let _ = n;
                }
                let z_const = if CONST_Z {
                    sanitize_depth(tri.z[0] + tri.depth_bias)
                } else {
                    0.0
                };
                let mut m = row_pass;
                while m != 0 {
                    let lx = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let idx = (base + lx) & TILE_MASK;
                    cache.color[idx] = px;
                    cache.depth[idx] = if CONST_Z {
                        z_const
                    } else {
                        const_sloped_z(tri, tile.x + lx as i32, py)
                    };
                }
                dirty_c |= row_bit;
                dirty_d |= row_bit;
                for bx in bx0..=bx1 {
                    let block_bits = ((row_pass >> ((bx & 3) * 8)) & 0xFF) as u64;
                    if block_bits == 0 {
                        continue;
                    }
                    let b = ((by << 2) | bx) as usize & 15;
                    hiz_written[b] |= block_bits << (shift & 63);
                    *hiz_blocks |= 1u16 << (b & 15);
                }
            }
            cache.dirty_color = dirty_c;
            cache.dirty_depth = dirty_d;
        }
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        self.tighten_hiz(tri);
    }

    /// VRS-packed early-Z quad walk: each covered quad stages a 2x2 centre sample.
    #[inline(never)]
    fn zless_span_vrs<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        self.zless_span_impl::<LEQUAL, COVERED, true>(tri, x0, y0, x1, y1);
    }

    /// Fine per-quad early-Z walk: each covered quad fills one batch slot through
    /// `queue_generic_quad`, keeping the interpolation loop out of this function.
    #[inline(never)]
    fn zless_span_fine<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        self.zless_span_impl::<LEQUAL, COVERED, false>(tri, x0, y0, x1, y1);
    }

    /// The early-Z quad walk over one clipped tile box. `COVERED` skips the fill-rule compare
    /// when the caller proved every sample inside, leaving coverage to the bounds mask. The
    /// per-triangle constants stay in `ZlessTri` and the quad sample point is rebuilt from the
    /// scalar `qx`, so no vector stays live across a flush call or a loop stack check.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn zless_span_impl<const LEQUAL: bool, const COVERED: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        // The binner always appends `3 * vary_stride` interleaved varying values per triangle.
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        // A batch left by another triangle can only hold quads at other pixels, so its
        // front-facing mismatch can flush once here instead of once per quad below.
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        zless_tri(&mut self.zless, tri, x0, y0, x1, y1);
        let tile = *self.tile;
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        // Horizontal 8x8 blocks touched by the clipped box, so a rejected block row can
        // skip all four quad rows of its 8-pixel band at once.
        let bx0 = ((x0 - tile.x) >> 3) as u32;
        let bx1 = ((x1 - 1 - tile.x) >> 3) as u32;
        let x_blocks = ((1u16 << (bx1 - bx0 + 1)) - 1) << bx0;
        // Sample points are half-integers, so `+ 0.5` here is exact and equals the previous
        // scanline's `+ 2.0` step bit for bit: no edge drift either way.
        let x_start = x0 & !1;
        // Quads wholly inside the clipped box need no per-lane bounds mask.
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ly = qy - tile.y;
            if skip_blocks != 0 && (ly as u32) < TILE_SIZE as u32 && (ly & 7) == 0 {
                let by = (ly >> 3) as u32;
                let row = x_blocks << (by << 2);
                if skip_blocks & row == row {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        let rows = ((y1.min(qy + 8) - qy + 1) / 2) as usize;
                        let cols = ((x1 - x_start + 1) / 2) as usize;
                        cache.hiz_skips += rows * cols;
                    }
                    qy += 8;
                    continue;
                }
            }
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let pair_y = (ly as u32) < (TILE_SIZE - 1) as u32;
            let row_interior = qy >= y0 && qy + 1 < y1;
            let mut qx = x_start;
            while qx < x1 {
                let lx = qx - tile.x;
                // A quad on a block boundary spans two bounds, so only skip whole quads.
                if skip_blocks != 0
                    && (lx & 7) != 7
                    && (ly & 7) != 7
                    && skip_blocks & (1 << hiz_block_local(lx, ly)) != 0
                {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        cache.hiz_skips += 1;
                    }
                    qx += 2;
                    continue;
                }
                let pair_ok = qx + 2 < x1 && pair_y && (lx as u32) <= (TILE_SIZE - 4) as u32;
                if pair_ok {
                    let lxb = lx + 2;
                    let skip_b = skip_blocks != 0
                        && (lxb & 7) != 7
                        && (ly & 7) != 7
                        && skip_blocks & (1 << hiz_block_local(lxb, ly)) != 0;
                    if !skip_b {
                        let interior = row_interior && qx >= x_int0 && qx + 2 < x_int1;
                        self.zless_quad_pair::<LEQUAL, COVERED, VRS>(tri, qx, qy, interior, src);
                        qx += 4;
                        continue;
                    }
                }
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                self.zless_quad::<LEQUAL, COVERED, VRS>(tri, qx, qy, interior, src);
                qx += 2;
            }
            qy += 2;
        }
        self.finish_staged_vrs(tri);
        self.tighten_hiz(tri);
    }

    /// Blocks whose stored `max_z` proves every sample behind them fails the depth test.
    #[inline(always)]
    fn hiz_skip_mask<const LEQUAL: bool>(&self, tri: &PreparedTri) -> u16 {
        let Some(cache) = self.cache.as_ref() else {
            return 0;
        };
        if !cache.hiz_valid {
            return 0;
        }
        let mut min_z = tri.z[0].min(tri.z[1]).min(tri.z[2]) + tri.depth_bias;
        if !min_z.is_finite() {
            return 0;
        }
        min_z = min_z.clamp(0.0, 1.0);
        let zl = Lane4::splat_f32(min_z);
        let mut mask = 0u16;
        for (i, block) in cache.hiz_max.as_chunks::<4>().0.iter().enumerate() {
            let max_z = Lane4::from_f32s(block[0], block[1], block[2], block[3]);
            let reject = if LEQUAL { zl.gt(max_z) } else { zl.ge(max_z) };
            mask |= ((reject.bitmask() & 0xF) as u16) << (i * 4);
        }
        mask
    }

    /// `hiz_skip_mask` monomorphized on the draw's depth func, for callers that are not
    /// themselves const-generic.
    #[inline(always)]
    fn hiz_skip_mask_any(&self, tri: &PreparedTri) -> u16 {
        if self.lequal {
            self.hiz_skip_mask::<true>(tri)
        } else {
            self.hiz_skip_mask::<false>(tri)
        }
    }

    /// Folds this triangle's writes into the tile's running per-block coverage. A block whose
    /// pixels every triangle together overwrote is bounded by the highest depth any of them
    /// stored, so the running max stays a valid bound even after a later, nearer triangle.
    fn tighten_hiz(&mut self, tri: &PreparedTri) {
        let blocks = core::mem::take(&mut self.hiz.tri_blocks);
        if !self.hiz_track || blocks == 0 {
            return;
        }
        let finite = tri.z.iter().all(|z| z.is_finite()) && tri.depth_bias.is_finite();
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        if !finite {
            // A non-finite depth is stored as 1.0, which can exceed any bound this draw
            // inherited, so the tile must never be persisted from this state.
            self.hiz.tainted = true;
            cache.hiz_valid = false;
            return;
        }
        if !cache.hiz_valid {
            return;
        }
        let max_z = (tri.z[0].max(tri.z[1]).max(tri.z[2]) + tri.depth_bias).clamp(0.0, 1.0);
        let mut m = blocks;
        while m != 0 {
            let b = (m.trailing_zeros() as usize) & 15;
            m &= m - 1;
            if max_z > self.hiz.written_z[b] {
                self.hiz.written_z[b] = max_z;
            }
            if self.hiz.written[b] == u64::MAX {
                cache.hiz_max[b] = cache.hiz_max[b].min(self.hiz.written_z[b]);
            }
        }
    }

    /// One quad of the early-Z walk: coverage from the fill rules (or the caller's proof),
    /// the clipped-box mask, the pending-quad flush, then `w`, `z`, the early-Z compare and
    /// the queue. The sample point is rebuilt after the flush so no vector spans the call.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn zless_quad<const LEQUAL: bool, const COVERED: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        interior: bool,
        src: &[f32],
    ) {
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        if COVERED {
            let mut cov_bits = 0xF;
            if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
                if qx < bx0 {
                    cov_bits &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov_bits &= !0b1010;
                }
                if qy < by0 {
                    cov_bits &= !0b0011;
                }
                if qy + 1 >= by1 {
                    cov_bits &= !0b1100;
                }
            }
            if cov_bits == 0 {
                return;
            }
            // Coverage needs no edge values, so the same-pixel flush runs before any vector.
            if self.batch.multi_tri && self.pending_has_quad(qx, qy) {
                self.finish_staged_vrs(tri);
                self.flush();
            }
            let xs = quad_xs(qx, &self.zless);
            let inv_area = self.zless.inv_area;
            let w2 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]).mul(inv_area);
            let w1 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]).mul(inv_area);
            let cur = self.load_depth_quad(qx, qy);
            self.zless_queue_quad::<LEQUAL, VRS>(tri, qx, qy, w1, w2, cov_bits, cur, src);
            return;
        }
        let xs = quad_xs(qx, &self.zless);
        let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
        let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let mut cov_bits = e0
            .ge(self.zless.eth[0])
            .and(e1.ge(self.zless.eth[1]))
            .and(e2.ge(self.zless.eth[2]))
            .bitmask();
        if cov_bits == 0 {
            return;
        }
        if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
            if qx < bx0 {
                cov_bits &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov_bits &= !0b1010;
            }
            if qy < by0 {
                cov_bits &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_bits &= !0b1100;
            }
            if cov_bits == 0 {
                return;
            }
        }
        if self.batch.multi_tri && self.pending_has_quad(qx, qy) {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let inv_area = self.zless.inv_area;
        let w2 = e0.mul(inv_area);
        let w1 = e2.mul(inv_area);
        let cur = self.load_depth_quad(qx, qy);
        self.zless_queue_quad::<LEQUAL, VRS>(tri, qx, qy, w1, w2, cov_bits, cur, src);
    }

    /// Queues one covered quad whose depth quad `cur` is already loaded.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn zless_queue_quad<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        w1: Lane4,
        w2: Lane4,
        cov_bits: u32,
        cur: Lane4,
        src: &[f32],
    ) {
        let z = interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias);
        let zl = z.max(self.zless.zero).min(self.zless.one);
        let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
        let ok_bits = cov_bits & pass.bitmask();
        if ok_bits == 0 {
            return;
        }
        if VRS {
            self.push_vrs_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        } else {
            self.queue_fine_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        }
    }

    /// Queues two adjacent early-Z quads, sharing the per-triangle depth constants.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn zless_queue_pair<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        w1a: Lane4,
        w2a: Lane4,
        cov_a: u32,
        cur_a: Lane4,
        w1b: Lane4,
        w2b: Lane4,
        cov_b: u32,
        cur_b: Lane4,
        src: &[f32],
    ) {
        let zc = self.zless.zc;
        let bias = self.zless.bias;
        let zero = self.zless.zero;
        let one = self.zless.one;
        let za = zc[0].add(w1a.mul(zc[1])).add(w2a.mul(zc[2]));
        let zb = zc[0].add(w1b.mul(zc[1])).add(w2b.mul(zc[2]));
        let (za, zb) = if bias != 0.0 {
            let b = Lane4::splat_f32(bias);
            (za.add(b), zb.add(b))
        } else {
            (za, zb)
        };
        let zla = za.max(zero).min(one);
        let zlb = zb.max(zero).min(one);
        let ok_a = cov_a & if LEQUAL { zla.le(cur_a) } else { zla.lt(cur_a) }.bitmask();
        let ok_b = cov_b & if LEQUAL { zlb.le(cur_b) } else { zlb.lt(cur_b) }.bitmask();
        if ok_a != 0 {
            if VRS {
                self.push_vrs_quad(tri, qx, qy, cov_a, ok_a, w1a, w2a, za, src);
            } else {
                self.queue_fine_quad(tri, qx, qy, cov_a, ok_a, w1a, w2a, za, src);
            }
        }
        if ok_b != 0 {
            if VRS {
                self.push_vrs_quad(tri, qx + 2, qy, cov_b, ok_b, w1b, w2b, zb, src);
            } else {
                self.queue_fine_quad(tri, qx + 2, qy, cov_b, ok_b, w1b, w2b, zb, src);
            }
        }
    }

    /// Two horizontally adjacent early-Z quads sharing one pair of contiguous row loads.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn zless_quad_pair<const LEQUAL: bool, const COVERED: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        interior: bool,
        src: &[f32],
    ) {
        let qxb = qx + 2;
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        if COVERED {
            if interior {
                if self.batch.multi_tri
                    && (self.pending_has_quad(qx, qy) || self.pending_has_quad(qxb, qy))
                {
                    self.finish_staged_vrs(tri);
                    self.flush();
                }
                let (cur_a, cur_b) = match self.load_depth_pair(qx, qy) {
                    Some(pair) => pair,
                    None => self.load_depth_pair_fallback(qx, qy),
                };
                let xs_a = quad_xs(qx, &self.zless);
                let xs_b = xs_a.add(self.zless.two);
                let inv_area = self.zless.inv_area;
                let ea0 = self.zless.ea[0];
                let ey0 = self.zless.ey[0];
                let ea2 = self.zless.ea[2];
                let ey2 = self.zless.ey[2];
                let w2a = xs_a.mul(ea0).add(ey0).mul(inv_area);
                let w1a = xs_a.mul(ea2).add(ey2).mul(inv_area);
                let w2b = xs_b.mul(ea0).add(ey0).mul(inv_area);
                let w1b = xs_b.mul(ea2).add(ey2).mul(inv_area);
                self.zless_queue_pair::<LEQUAL, VRS>(
                    tri, qx, qy, w1a, w2a, 0xF, cur_a, w1b, w2b, 0xF, cur_b, src,
                );
                return;
            }
            self.zless_pair_covered_bounds::<LEQUAL, VRS>(tri, qx, qy, src);
            return;
        }
        let xs_a = quad_xs(qx, &self.zless);
        let xs_b = xs_a.add(self.zless.two);
        let e0a = xs_a.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e1a = xs_a.mul(self.zless.ea[1]).add(self.zless.ey[1]);
        let e2a = xs_a.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let mut cov_a = e0a
            .ge(self.zless.eth[0])
            .and(e1a.ge(self.zless.eth[1]))
            .and(e2a.ge(self.zless.eth[2]))
            .bitmask();
        if !interior && cov_a != 0 && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
            if qx < bx0 {
                cov_a &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov_a &= !0b1010;
            }
            if qy < by0 {
                cov_a &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_a &= !0b1100;
            }
        }
        let e0b = xs_b.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e1b = xs_b.mul(self.zless.ea[1]).add(self.zless.ey[1]);
        let e2b = xs_b.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let mut cov_b = e0b
            .ge(self.zless.eth[0])
            .and(e1b.ge(self.zless.eth[1]))
            .and(e2b.ge(self.zless.eth[2]))
            .bitmask();
        if !interior && cov_b != 0 && (qxb < bx0 || qxb + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
            if qxb < bx0 {
                cov_b &= !0b0101;
            }
            if qxb + 1 >= bx1 {
                cov_b &= !0b1010;
            }
            if qy < by0 {
                cov_b &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_b &= !0b1100;
            }
        }
        if cov_a == 0 && cov_b == 0 {
            return;
        }
        if self.batch.multi_tri
            && ((cov_a != 0 && self.pending_has_quad(qx, qy))
                || (cov_b != 0 && self.pending_has_quad(qxb, qy)))
        {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let (cur_a, cur_b) = match self.load_depth_pair(qx, qy) {
            Some(pair) => pair,
            None => self.load_depth_pair_fallback(qx, qy),
        };
        let inv_area = self.zless.inv_area;
        let w2a = e0a.mul(inv_area);
        let w1a = e2a.mul(inv_area);
        let w2b = e0b.mul(inv_area);
        let w1b = e2b.mul(inv_area);
        self.zless_queue_pair::<LEQUAL, VRS>(
            tri, qx, qy, w1a, w2a, cov_a, cur_a, w1b, w2b, cov_b, cur_b, src,
        );
    }

    /// Covered pair on a triangle bounds edge: coverage is the bounds mask alone, and the
    /// boundary path stays out of the interior pair loop's hot code.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn zless_pair_covered_bounds<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        src: &[f32],
    ) {
        let qxb = qx + 2;
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        let mut cov_a = 0xF;
        let mut cov_b = 0xF;
        if qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1 {
            if qx < bx0 {
                cov_a &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov_a &= !0b1010;
            }
            if qy < by0 {
                cov_a &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_a &= !0b1100;
            }
        }
        if qxb < bx0 || qxb + 1 >= bx1 || qy < by0 || qy + 1 >= by1 {
            if qxb < bx0 {
                cov_b &= !0b0101;
            }
            if qxb + 1 >= bx1 {
                cov_b &= !0b1010;
            }
            if qy < by0 {
                cov_b &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_b &= !0b1100;
            }
        }
        if cov_a == 0 && cov_b == 0 {
            return;
        }
        // Coverage needs no edge values, so the same-pixel flush runs before any vector.
        if self.batch.multi_tri
            && ((cov_a != 0 && self.pending_has_quad(qx, qy))
                || (cov_b != 0 && self.pending_has_quad(qxb, qy)))
        {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let (cur_a, cur_b) = match self.load_depth_pair(qx, qy) {
            Some(pair) => pair,
            None => self.load_depth_pair_fallback(qx, qy),
        };
        let xs_a = quad_xs(qx, &self.zless);
        let xs_b = xs_a.add(self.zless.two);
        let inv_area = self.zless.inv_area;
        let ea0 = self.zless.ea[0];
        let ey0 = self.zless.ey[0];
        let ea2 = self.zless.ea[2];
        let ey2 = self.zless.ey[2];
        let w2a = xs_a.mul(ea0).add(ey0).mul(inv_area);
        let w1a = xs_a.mul(ea2).add(ey2).mul(inv_area);
        let w2b = xs_b.mul(ea0).add(ey0).mul(inv_area);
        let w1b = xs_b.mul(ea2).add(ey2).mul(inv_area);
        self.zless_queue_pair::<LEQUAL, VRS>(
            tri, qx, qy, w1a, w2a, cov_a, cur_a, w1b, w2b, cov_b, cur_b, src,
        );
    }

    /// Untested sibling of `tile_tri_opaque_zless`: no depth test or stencil, so opaque
    /// draws skip the per-pixel test; fast-blend draws also reach here and still read
    /// the loaded tile. A provably interior tile writes every quad straight-line;
    /// boundary tiles keep the generic per-quad coverage.
    #[inline(never)]
    fn tile_tri_opaque_untested(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let ctx = self.ctx;
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        // The full-tile strip writes batch slots directly, so it cannot carry VRS quads.
        if !self.vrs {
            let covers_tile = tri_covers_tile(tri, tile, ctx.clip, width, height);
            let affine = tri.inv_w[0].is_finite()
                && tri.inv_w[0] >= f32::MIN_POSITIVE
                && tri_const_inv_inv_w(tri.inv_w).is_some();
            let covered = covers_tile || (affine && box_interior(tri, x0, y0, x1, y1));
            // Only an affine strip needs the covered walk; non-affine or depth-reading
            // covered tiles keep the generic quad loop or the full-tile walk.
            let simple = ctx.vary_stride == 0 && !self.needs_z;
            let edges = tri.edges();
            let exact_axis = affine && !simple && edges[0].b == 0.0 && edges[2].a == 0.0;
            let affine_strip = exact_axis || (affine && !self.needs_z);
            let call_affine = covered && affine_strip;
            if call_affine || covers_tile {
                let code = usize::from(!call_affine);
                UNTESTED_COVERED[code](self, tri, tile);
                return;
            }
        }
        // A queued batch from another triangle with a different facing flushes once here,
        // so the quad loop needs no per-quad facing check.
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        let edges = tri.edges();
        let ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        let eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        let ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        let eth = edge_thresholds(&edges);
        let inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.ea = ea;
        self.zless.eb = eb;
        self.zless.ec = ec;
        self.zless.eth = eth;
        self.zless.inv_area = inv_area;
        let needs_z = self.needs_z;
        let zc = tri_lane(tri.z);
        if needs_z {
            self.zless.zc = zc;
        }
        let const_inv_inv_w = tri_const_inv_inv_w(tri.inv_w);
        self.zless.const_inv_inv_w = const_inv_inv_w;
        if const_inv_inv_w.is_some() {
            self.zless.inv_w = Lane4::splat_f32(tri.inv_w[0]);
        } else {
            self.zless.iwc = tri_lane(tri.inv_w);
        }
        let bias = tri.depth_bias;
        self.zless.bias = bias;
        let zero = self.zless.zero;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let vrs = self.vrs;
        // Sample points are half-integers, so adding 2.0 to them is exact: no edge drift.
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = x_start;
            loop {
                let xs = quad_xs(qx, &self.zless);
                let e0 = xs.mul(ea[0]).add(ey[0]);
                let e1 = xs.mul(ea[1]).add(ey[1]);
                let e2 = xs.mul(ea[2]).add(ey[2]);
                let c0 = e0.ge(eth[0]);
                let c1 = e1.ge(eth[1]);
                let c2 = e2.ge(eth[2]);
                let cov = c0.and(c1).and(c2);
                let mut cov_bits = cov.bitmask();
                if cov_bits != 0 {
                    if qx < x0 || qx + 1 >= x1 || qy < y0 || qy + 1 >= y1 {
                        if qx < x0 {
                            cov_bits &= !0b0101;
                        }
                        if qx + 1 >= x1 {
                            cov_bits &= !0b1010;
                        }
                        if qy < y0 {
                            cov_bits &= !0b0011;
                        }
                        if qy + 1 >= y1 {
                            cov_bits &= !0b1100;
                        }
                    }
                    if cov_bits != 0 {
                        // No depth test, so a same-quad flush is unnecessary: the flush
                        // commits queued quads in order, which keeps painter's order.
                        let w1 = e2.mul(inv_area);
                        let w2 = e0.mul(inv_area);
                        let z = if needs_z {
                            interp_depth_lane(&zc, w1, w2, bias)
                        } else {
                            zero
                        };
                        if vrs {
                            self.push_vrs_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
                        } else {
                            self.queue_fine_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
                        }
                    }
                }
                qx += 2;
                if qx >= x1 {
                    break;
                }
            }
            qy += 2;
            rows -= 1;
        }
        self.finish_staged_vrs(tri);
    }

    /// Covered affine fast path for `tile_tri_opaque_untested`: the caller proved every
    /// sample in the clipped box passes every fill rule and `inv_w` is constant, so the
    /// varying value is a plane in the quad sample coordinates. Each strip adds one
    /// per-varying row term and one precomputed column term.
    #[inline(never)]
    fn tile_tri_opaque_untested_covered_affine(&mut self, tri: &PreparedTri, tile: Rect) {
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
        // This path fills whole strips from slot 0, so any queued batch lands first.
        if self.pending_len() > 0 || self.batch.multi_tri {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
        let need_inv_w = self.need_inv_w;
        let zero = self.zless.zero;
        let edges = tri.edges();
        let skip_w_scale = need_inv_w && tri.inv_w[0] == 1.0;
        let needs_z = self.needs_z;
        // Boundary quads reuse the generic queue, which reads its per-triangle constants
        // from `zless`; keeping the same home avoids spilling them across the strip loops.
        self.zless.ea[0] = Lane4::splat_f32(edges[0].a);
        self.zless.eb[0] = Lane4::splat_f32(edges[0].b);
        self.zless.ec[0] = Lane4::splat_f32(edges[0].c);
        self.zless.ea[2] = Lane4::splat_f32(edges[2].a);
        self.zless.eb[2] = Lane4::splat_f32(edges[2].b);
        self.zless.ec[2] = Lane4::splat_f32(edges[2].c);
        self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.zc = tri_lane(tri.z);
        self.zless.bias = tri.depth_bias;
        self.zless.inv_w = if need_inv_w {
            Lane4::splat_f32(tri.inv_w[0])
        } else {
            zero
        };
        self.zless.const_inv_inv_w = Some(Lane4::splat_f32(1.0 / tri.inv_w[0]));
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let y_int0 = (y0 + 1) & !1;
        let y_int1 = y1 - 1;
        let builtin_mask = ctx.builtin_mask;
        let need_w_builtin = builtin_mask & FRAG_COORD_W_MASK != 0;
        let need_xy_builtin = builtin_mask & FRAG_COORD_XY_MASK != 0;
        let height = ctx.height;
        let simple = stride == 0 && !needs_z;
        let inv_inv_w_lane = Lane4::splat_f32(1.0 / tri.inv_w[0]);
        let pw_scale = if !need_inv_w {
            0.0
        } else if skip_w_scale {
            1.0
        } else {
            1.0 / tri.inv_w[0]
        };
        // e0 depends only on x and e2 only on y when those edge terms vanish; then the
        // generic two-step varying form collapses to one row term and one column term.
        let exact_axis = !simple && edges[0].b == 0.0 && edges[2].a == 0.0;
        if exact_axis {
            let Batch {
                affine_base,
                affine_dx,
                affine_dy,
                ..
            } = &mut *self.batch;
            for (i, v) in src.chunks_exact(3).take(stride).enumerate() {
                let [a, d1, d2] = v else { continue };
                affine_base[i] = *a;
                affine_dy[i] = *d1;
                affine_dx[i] = *d2;
            }
        } else if stride != 0 {
            let scale = tri.inv_area * pw_scale;
            let Batch {
                affine_base,
                affine_dx,
                affine_dy,
                ..
            } = &mut *self.batch;
            for (i, v) in src.chunks_exact(3).take(stride).enumerate() {
                let [a, d1, d2] = v else { continue };
                let s1 = *d1 * scale;
                let s2 = *d2 * scale;
                affine_dx[i] = s1 * edges[2].a + s2 * edges[0].a;
                affine_dy[i] = s1 * edges[2].b + s2 * edges[0].b;
                affine_base[i] = *a + s1 * edges[2].c + s2 * edges[0].c;
            }
        }
        if exact_axis || stride != 0 {
            let n_cols = (((x1 - x_start) + 1) / 2).clamp(0, AFFINE_COLS as i32) as usize;
            if exact_axis {
                let ys_first = quad_ys(y0 & !1, &self.zless);
                let ey0_lane = self.zless.eb[0].mul(ys_first).add(self.zless.ec[0]);
                let ea0 = self.zless.ea[0];
                let inv_area = self.zless.inv_area;
                for k in 0..n_cols {
                    let qx = x_start + 2 * k as i32;
                    let xs = quad_xs(qx, &self.zless);
                    let e0 = xs.mul(ea0).add(ey0_lane);
                    let w2 = e0.mul(inv_area);
                    let pw2 = if !need_inv_w {
                        zero
                    } else if skip_w_scale {
                        w2
                    } else {
                        w2.mul(inv_inv_w_lane)
                    };
                    self.batch.affine_col_w2[k] = w2;
                    self.batch.affine_col_pw2[k] = pw2;
                }
            } else {
                for k in 0..n_cols {
                    let qx = x_start + 2 * k as i32;
                    self.batch.affine_col_pw2[k] = quad_xs(qx, &self.zless);
                }
            }
        }
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            let row_interior = qy >= y_int0 && qy < y_int1;
            self.zless.ey[0] = self.zless.eb[0].mul(ys).add(self.zless.ec[0]);
            self.zless.ey[2] = self.zless.eb[2].mul(ys).add(self.zless.ec[2]);
            let frag_y = if need_xy_builtin {
                Lane4::splat_f32(height).sub(ys)
            } else {
                zero
            };
            let mut exact_z_row = zero;
            if row_interior {
                if exact_axis {
                    let e2 = self.zless.ey[2].add(zero);
                    let inv_area = self.zless.inv_area;
                    let w1 = e2.mul(inv_area);
                    let pw1 = if !need_inv_w {
                        zero
                    } else if skip_w_scale {
                        w1
                    } else {
                        w1.mul(inv_inv_w_lane)
                    };
                    let zc = self.zless.zc;
                    if needs_z {
                        exact_z_row = zc[0].add(w1.mul(zc[1]));
                    }
                    if stride != 0 {
                        let Batch {
                            affine_row,
                            affine_base,
                            affine_dy,
                            ..
                        } = &mut *self.batch;
                        for i in 0..stride {
                            affine_row[i] = Lane4::splat_f32(affine_base[i])
                                .add(Lane4::splat_f32(affine_dy[i]).mul(pw1));
                        }
                    }
                } else if stride != 0 {
                    let y_top = qy as f32 + 0.5;
                    let y_bot = qy as f32 + 1.5;
                    let Batch {
                        affine_row,
                        affine_base,
                        affine_dy,
                        ..
                    } = &mut *self.batch;
                    for i in 0..stride {
                        let base = affine_base[i];
                        let dy = affine_dy[i];
                        let top = base + dy * y_top;
                        let bot = base + dy * y_bot;
                        affine_row[i] = Lane4::from_f32s(top, top, bot, bot);
                    }
                }
            }
            let mut qx = x_start;
            if row_interior {
                while qx < x_int0 && qx < x1 {
                    let cov = quad_cov_bounds(qx, qy, x0, y0, x1, y1);
                    if cov != 0 {
                        self.covered_exact_quad(tri, qx, qy, cov, src);
                    }
                    qx += 2;
                }
                while qx + 6 < x_int1 {
                    if self.batch.quads > 0 {
                        self.flush();
                    }
                    {
                        let col0 = ((qx - x_start) >> 1) as usize;
                        let mut xs_arr = [zero; QUADS_PER_BATCH];
                        if need_xy_builtin {
                            for ql in 0..QUADS_PER_BATCH {
                                xs_arr[ql] = quad_xs(qx + (ql as i32) * 2, &self.zless);
                            }
                        }
                        let inv_w_lane = self.zless.inv_w;
                        let zc2 = self.zless.zc[2];
                        let bias = self.zless.bias;
                        {
                            let Batch {
                                qx: bqx,
                                qy: bqy,
                                depth,
                                inv_w,
                                frag_x,
                                frag_y: bfy,
                                affine_col_w2,
                                affine_col_pw2,
                                affine_row,
                                affine_dx,
                                fs_in,
                                ..
                            } = &mut *self.batch;
                            for ql in 0..QUADS_PER_BATCH {
                                let slot_qx = qx + (ql as i32) * 2;
                                bqx[ql] = slot_qx;
                                bqy[ql] = qy;
                                if needs_z {
                                    let z = exact_z_row.add(affine_col_w2[col0 + ql].mul(zc2));
                                    depth[ql] = if bias != 0.0 {
                                        z.add(Lane4::splat_f32(bias))
                                    } else {
                                        z
                                    };
                                } else {
                                    depth[ql] = zero;
                                }
                                if need_w_builtin {
                                    inv_w[ql] = inv_w_lane;
                                }
                                if need_xy_builtin {
                                    frag_x[ql] = xs_arr[ql];
                                    bfy[ql] = frag_y;
                                }
                            }
                            if stride != 0 {
                                for i in 0..stride {
                                    let d = Lane4::splat_f32(affine_dx[i]);
                                    let row = affine_row[i];
                                    let Some(out) = fs_in.get_mut(i) else {
                                        continue;
                                    };
                                    for ql in 0..QUADS_PER_BATCH {
                                        out.0[ql] = row.add(d.mul(affine_col_pw2[col0 + ql]));
                                    }
                                }
                            }
                        }
                        #[cfg(test)]
                        if !exact_axis {
                            self.direct_affine_quads += QUADS_PER_BATCH;
                        }
                    }
                    self.batch.cov = 0xFFFF;
                    self.batch.early_ok = 0xFFFF;
                    self.batch.rows |= quad_row_mask(qy, tile.y, 0xF);
                    self.batch.quads = QUADS_PER_BATCH;
                    self.flush();
                    qx += 2 * QUADS_PER_BATCH as i32;
                }
                while qx < x1 {
                    let cov = if qx >= x_int0 && qx < x_int1 {
                        0xF
                    } else {
                        quad_cov_bounds(qx, qy, x0, y0, x1, y1)
                    };
                    if cov != 0 {
                        self.covered_exact_quad(tri, qx, qy, cov, src);
                    }
                    qx += 2;
                }
            } else {
                while qx < x1 {
                    let cov = quad_cov_bounds(qx, qy, x0, y0, x1, y1);
                    if cov != 0 {
                        self.covered_exact_quad(tri, qx, qy, cov, src);
                    }
                    qx += 2;
                }
            }
            qy += 2;
        }
        if self.batch.quads > 0 {
            self.flush();
        }
    }

    /// One covered quad with the generic loop's exact edge, weight, depth, and varying
    /// arithmetic; used for box-edge and leftover quads.
    #[inline(never)]
    fn covered_exact_quad(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        src: &[f32],
    ) {
        let xs = quad_xs(qx, &self.zless);
        let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let inv_area = self.zless.inv_area;
        let w1 = e2.mul(inv_area);
        let w2 = e0.mul(inv_area);
        let z = if self.needs_z {
            interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias)
        } else {
            self.zless.zero
        };
        self.queue_fine_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
    }

    /// Full-tile untested: all 1024 pixels are covered, so each quad is 0xF. Opaque
    /// draws overwrite; fast-blend draws still blend over the loaded tile.
    /// The caller proved every tile corner is strictly inside every edge. A full row is
    /// exactly four 4-quad strips, so each strip fills the batch and flushes once.
    #[inline(never)]
    fn tile_tri_opaque_untested_full(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
        // A flat draw with no depth, varyings, or builtins only fills the batch slots.
        if !ctx.needs_depth && ctx.builtin_mask == 0 && ctx.vary_stride == 0 {
            if self.vary.get(tri.vary_base..tri.vary_base).is_none() {
                return;
            }
            if self.batch.quads > 0 {
                self.flush();
            }
            self.batch.front = tri.front_facing;
            let mut qy = tile.y;
            let mut rows = (TILE_SIZE / 2) as u32;
            while rows != 0 {
                let mut qx = tile.x;
                let mut strips = (TILE_SIZE as usize / (2 * QUADS_PER_BATCH)) as u32;
                while strips != 0 {
                    let zero = self.zless.zero;
                    for ql in 0..QUADS_PER_BATCH {
                        self.batch.qx[ql] = qx;
                        self.batch.qy[ql] = qy;
                        self.batch.depth[ql] = zero;
                        self.batch.quad_keys[ql] = quad_key(qx, qy);
                        qx += 2;
                    }
                    self.batch.cov |= 0xFFFF;
                    self.batch.early_ok |= 0xFFFF;
                    self.batch.rows |= quad_row_mask(qy, tile.y, 0xF);
                    self.batch.quads = QUADS_PER_BATCH;
                    self.flush();
                    strips -= 1;
                }
                qy += 2;
                rows -= 1;
            }
            return;
        }
        self.tile_tri_opaque_untested_full_general(tri, tile);
    }

    /// General full-tile untested strips: depth, varyings, or builtins are present.
    #[inline(never)]
    fn tile_tri_opaque_untested_full_general(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
        // Every strip below fills all four slots, so an earlier partial batch lands first.
        if self.batch.quads > 0 {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        self.zless.const_inv_inv_w = if tri.inv_w[0] == tri.inv_w[1] && tri.inv_w[1] == tri.inv_w[2]
        {
            Some(Lane4::splat_f32(1.0).div(Lane4::splat_f32(tri.inv_w[0])))
        } else {
            None
        };
        let edges = tri.edges();
        self.zless.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.zless.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.zless.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.zc = tri_lane(tri.z);
        self.zless.iwc = tri_lane(tri.inv_w);
        self.zless.inv_w = Lane4::splat_f32(tri.inv_w[0]);
        self.zless.bias = tri.depth_bias;
        let needs_z = ctx.needs_depth || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        // The binner always appends `3 * vary_stride` interleaved varying values.
        let vary = self.vary;
        let base = tri.vary_base;
        let stride = ctx.vary_stride;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
        // A full tile is 32x32 pixels: 16 quad rows of 4 strips of 4 quads. Counted loops
        // avoid the optimizer's overflow-guard split around runtime `tile + TILE_SIZE` bounds.
        let mut qy = tile.y;
        let mut rows = (TILE_SIZE / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = tile.x;
            let mut strips = (TILE_SIZE as usize / (2 * QUADS_PER_BATCH)) as u32;
            while strips != 0 {
                self.untested_full_quad(qx, qy, 0, needs_z, src);
                self.untested_full_quad(qx + 2, qy, 1, needs_z, src);
                self.untested_full_quad(qx + 4, qy, 2, needs_z, src);
                self.untested_full_quad(qx + 6, qy, 3, needs_z, src);
                qx += 2 * QUADS_PER_BATCH as i32;
                // The strip fills all four batch slots, so one flush commits them in order.
                self.batch.quads = QUADS_PER_BATCH;
                self.flush();
                strips -= 1;
            }
            qy += 2;
            rows -= 1;
        }
    }

    /// One quad of the full-tile untested strip. Inlined so the strip stays straight-line
    /// with no inner loop stack check; the sample point is rebuilt from `qx` so no vector
    /// stays live across the quad's varying loop.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn untested_full_quad(&mut self, qx: i32, qy: i32, ql: usize, needs_z: bool, src: &[f32]) {
        let xs = quad_xs(qx, &self.zless);
        let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let w1 = e2.mul(self.zless.inv_area);
        let w2 = e0.mul(self.zless.inv_area);
        let z = if needs_z {
            interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias)
        } else {
            self.zless.zero
        };
        self.queue_quad_slot_pre(qx, qy, 0xF, 0xF, w1, w2, z, ql, src);
    }

    /// Specialized opaque `Sampled2D` tile loop: edge coverage, one texture sample per quad,
    /// and a direct packed byte write, with no depth, stencil, blend, or VM work.
    #[inline(never)]
    fn tile_tri_sampled_opaque(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        sampler_slot: u8,
        uv_varying_slot: u16,
    ) {
        let ctx = self.ctx;
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ly0 = (y0 - tile.y) as usize;
        let ly1 = (y1 - tile.y) as usize;
        self.ensure_color_rows(row_range_mask(ly0, ly1));
        // `0` or `0xFF`: ORing the alpha byte is branchless and skips no sampler work.
        let alpha_byte = if ctx.force_opaque_alpha { 0xFF } else { 0 };
        let edges = tri.edges();
        let stride = TILE_STRIDE;
        let s = uv_varying_slot as usize;
        let vary = self.vary;
        let base = tri.vary_base;
        let affine = (tri.inv_w[0] - tri.inv_w[1]).abs() <= 1e-6
            && (tri.inv_w[0] - tri.inv_w[2]).abs() <= 1e-6;
        let const_inv_inv_w =
            affine.then(|| Lane4::splat_f32(1.0).div(Lane4::splat_f32(tri.inv_w[0])));
        // Equal `iw` makes `inv_w` constant, so the reciprocal is one per tile, not per quad.
        self.zless.const_inv_inv_w = const_inv_inv_w;
        self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.iwc = tri_lane(tri.inv_w);
        self.zless.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.zless.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.zless.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.zless.eth = edge_thresholds(&edges);
        let affine_grads = const_inv_inv_w.map(|inv_inv_w| {
            let u_tri = vary_triple(vary, base, s);
            let v_tri = vary_triple(vary, base, s + 1);
            Self::affine_uv_grads(&self.zless, inv_inv_w, u_tri, v_tri)
        });
        let fast_unit = ctx.samplers.fast_2d_unit(sampler_slot);
        if let (Some(unit), Some(inv_inv_w)) = (fast_unit, const_inv_inv_w) {
            if (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1) {
                self.tile_tri_sampled_opaque_interior(
                    tri,
                    tile,
                    x0,
                    y0,
                    x1,
                    y1,
                    uv_varying_slot,
                    unit,
                    inv_inv_w,
                );
                return;
            }
        }
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        // Sample points are half-integers, so adding 2.0 to them is exact: no edge drift.
        let x_start = x0 & !1;
        let mut u_buf = [Lane4::zero(); 4];
        let mut v_buf = [Lane4::zero(); 4];
        let mut qx_buf = [0i32; 4];
        let mut qy_buf = [0i32; 4];
        let mut cov_buf = [0u32; 4];
        let mut pending = 0usize;
        let mut rows_acc = 0u32;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let (u_row, v_row) = match affine_grads {
                Some((_, guy, guc, _, gvy, gvc)) => (guy.mul_add(ys, guc), gvy.mul_add(ys, gvc)),
                None => (Lane4::zero(), Lane4::zero()),
            };
            let mut qx = x_start;
            while qx < x1 {
                let xs = quad_xs(qx, &self.zless);
                let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
                let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
                let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
                let c0 = e0.ge(self.zless.eth[0]);
                let c1 = e1.ge(self.zless.eth[1]);
                let c2 = e2.ge(self.zless.eth[2]);
                let cov = c0.and(c1).and(c2);
                if cov.mask_any() {
                    let mut cov_bits = cov.bitmask();
                    if qx < x0 || qx + 1 >= x1 || qy < y0 || qy + 1 >= y1 {
                        if qx < x0 {
                            cov_bits &= !0b0101;
                        }
                        if qx + 1 >= x1 {
                            cov_bits &= !0b1010;
                        }
                        if qy < y0 {
                            cov_bits &= !0b0011;
                        }
                        if qy + 1 >= y1 {
                            cov_bits &= !0b1100;
                        }
                    }
                    if cov_bits != 0 {
                        let (u, v) = match affine_grads {
                            Some((gux, _, _, gvx, _, _)) => {
                                (gux.mul_add(xs, u_row), gvx.mul_add(xs, v_row))
                            }
                            None => {
                                let w1 = e2.mul(self.zless.inv_area);
                                let w2 = e0.mul(self.zless.inv_area);
                                let inv_inv_w =
                                    Lane4::splat_f32(1.0).div(inv_w_of(&self.zless.iwc, w1, w2));
                                let pw1 = w1.mul(inv_inv_w);
                                let pw2 = w2.mul(inv_inv_w);
                                (
                                    interp_varying(vary, base, s, pw1, pw2),
                                    interp_varying(vary, base, s + 1, pw1, pw2),
                                )
                            }
                        };
                        if let Some(unit) = fast_unit {
                            u_buf[pending] = u;
                            v_buf[pending] = v;
                            qx_buf[pending] = qx;
                            qy_buf[pending] = qy;
                            cov_buf[pending] = cov_bits;
                            pending += 1;
                            if pending == QUADS_PER_BATCH {
                                rows_acc |= write_sampled_quad_batch(
                                    cache, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf,
                                    pending, alpha_byte,
                                );
                                pending = 0;
                            }
                        } else {
                            let packed = sample_2d_packed(
                                ctx.samplers,
                                &mut self.zless,
                                qx,
                                sampler_slot,
                                u,
                                v,
                            );
                            // One interleaved pixel per lane, with the forced alpha OR'd in.
                            let lane = |i: usize| {
                                let p = packed[i & 3];
                                [p[0], p[1], p[2], p[3] | alpha_byte]
                            };
                            if cov_bits == 0xF {
                                let lane0 = ((qy - tile.y) as usize * stride
                                    + (qx - tile.x) as usize)
                                    & TILE_MASK;
                                cache.color[lane0] = lane(0);
                                cache.color[(lane0 + 1) & TILE_MASK] = lane(1);
                                cache.color[(lane0 + stride) & TILE_MASK] = lane(2);
                                cache.color[(lane0 + stride + 1) & TILE_MASK] = lane(3);
                                cache.mark_color_quad(lane0);
                            } else {
                                let mut m = cov_bits;
                                while m != 0 {
                                    let i = m.trailing_zeros() as usize;
                                    m &= m - 1;
                                    let px = qx + (i as i32 & 1);
                                    let py = qy + (i as i32 >> 1);
                                    let idx = ((py - tile.y) as usize * stride
                                        + (px - tile.x) as usize)
                                        & TILE_MASK;
                                    cache.color[idx] = lane(i);
                                    cache.mark_color(idx);
                                }
                            }
                        }
                    }
                }
                qx += 2;
            }
            qy += 2;
        }
        if let Some(unit) = fast_unit {
            if pending != 0 {
                rows_acc |= write_sampled_quad_batch(
                    cache, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf, pending,
                    alpha_byte,
                );
            }
            cache.dirty_color |= rows_acc;
        }
    }

    /// Linear gradients of an affine UV pair over sample `(x, y)`: `(du/dx, du/dy, u0,
    /// dv/dx, dv/dy, v0)`, each lane already a splat.
    #[inline(always)]
    fn affine_uv_grads(
        zless: &ZlessTri,
        inv_inv_w: Lane4,
        u_tri: (f32, f32, f32),
        v_tri: (f32, f32, f32),
    ) -> (Lane4, Lane4, Lane4, Lane4, Lane4, Lane4) {
        let scale = zless.inv_area.mul(inv_inv_w);
        let (u0, ud1, ud2) = u_tri;
        let (v0, vd1, vd2) = v_tri;
        let (u0, u1, u2) = (
            Lane4::splat_f32(u0),
            Lane4::splat_f32(ud1),
            Lane4::splat_f32(ud2),
        );
        let (v0, v1, v2) = (
            Lane4::splat_f32(v0),
            Lane4::splat_f32(vd1),
            Lane4::splat_f32(vd2),
        );
        let gux = u2.mul_add(zless.ea[0], u1.mul(zless.ea[2])).mul(scale);
        let guy = u2.mul_add(zless.eb[0], u1.mul(zless.eb[2])).mul(scale);
        let guc = u2
            .mul_add(zless.ec[0], u1.mul(zless.ec[2]))
            .mul_add(scale, u0);
        let gvx = v2.mul_add(zless.ea[0], v1.mul(zless.ea[2])).mul(scale);
        let gvy = v2.mul_add(zless.eb[0], v1.mul(zless.eb[2])).mul(scale);
        let gvc = v2
            .mul_add(zless.ec[0], v1.mul(zless.ec[2]))
            .mul_add(scale, v0);
        (gux, guy, guc, gvx, gvy, gvc)
    }

    /// Interior affine sampled tile: the box is provably covered, so no edge tests run.
    /// Fully covered aligned rows take 8-pixel strips of four quads per sample batch;
    /// clipped edge quads take a batched border pass.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_sampled_opaque_interior(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        uv_varying_slot: u16,
        unit: Fast2DUnit<'_>,
        inv_inv_w: Lane4,
    ) {
        let ctx = self.ctx;
        let alpha_byte = if ctx.force_opaque_alpha { 0xFF } else { 0 };
        let s = uv_varying_slot as usize;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let x_start = x0 & !1;
        let y_start = y0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let y_int0 = (y0 + 1) & !1;
        let y_int1 = y1 - 1;
        let u_tri = vary_triple(vary, base, s);
        let v_tri = vary_triple(vary, base, s + 1);
        let (gux, guy, guc, gvx, gvy, gvc) =
            Self::affine_uv_grads(&self.zless, inv_inv_w, u_tri, v_tri);
        let mut u_buf = [Lane4::zero(); 4];
        let mut v_buf = [Lane4::zero(); 4];
        let mut strips_end = x_int0;
        let mut qy = y_start;
        while qy < y1 {
            let full_row = qy >= y_int0 && qy < y_int1;
            if full_row {
                let ys = quad_ys(qy, &self.zless);
                let u_row = guy.mul_add(ys, guc);
                let v_row = gvy.mul_add(ys, gvc);
                let mut qx = x_int0;
                while qx + 6 < x_int1 {
                    let mut xs = quad_xs(qx, &self.zless);
                    let two = self.zless.two;
                    for k in 0..QUADS_PER_BATCH {
                        u_buf[k] = gux.mul_add(xs, u_row);
                        v_buf[k] = gvx.mul_add(xs, v_row);
                        xs = xs.add(two);
                    }
                    write_sampled_quad_strip(cache, tile, unit, &u_buf, &v_buf, qx, qy, alpha_byte);
                    qx += 2 * QUADS_PER_BATCH as i32;
                }
                strips_end = qx;
            }
            qy += 2;
        }
        let has_x_border = x_start < x_int0 || strips_end < x1;
        let mut qx_buf = [0i32; 4];
        let mut qy_buf = [0i32; 4];
        let mut cov_buf = [0u32; 4];
        let mut pending = 0usize;
        let mut qy = y_start;
        while qy < y1 {
            let full_row = qy >= y_int0 && qy < y_int1;
            if !has_x_border && full_row {
                qy += 2;
                continue;
            }
            let ys = quad_ys(qy, &self.zless);
            let u_row = guy.mul_add(ys, guc);
            let v_row = gvy.mul_add(ys, gvc);
            let mut starts = [0i32; 2];
            let mut ends = [0i32; 2];
            let ranges = if full_row {
                starts[0] = x_start;
                ends[0] = x_int0;
                starts[1] = strips_end;
                ends[1] = x1;
                2
            } else {
                starts[0] = x_start;
                ends[0] = x1;
                1
            };
            for r in 0..ranges {
                let mut qx = starts[r];
                let end = ends[r];
                while qx < end {
                    let mut cov = 0xFu32;
                    if qx < x0 {
                        cov &= !0b0101;
                    }
                    if qx + 1 >= x1 {
                        cov &= !0b1010;
                    }
                    if qy < y0 {
                        cov &= !0b0011;
                    }
                    if qy + 1 >= y1 {
                        cov &= !0b1100;
                    }
                    if cov != 0 {
                        let xs = quad_xs(qx, &self.zless);
                        u_buf[pending] = gux.mul_add(xs, u_row);
                        v_buf[pending] = gvx.mul_add(xs, v_row);
                        qx_buf[pending] = qx;
                        qy_buf[pending] = qy;
                        cov_buf[pending] = cov;
                        pending += 1;
                        if pending == QUADS_PER_BATCH {
                            write_sampled_quad_batch(
                                cache, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf,
                                pending, alpha_byte,
                            );
                            pending = 0;
                        }
                    }
                    qx += 2;
                }
            }
            qy += 2;
        }
        if pending != 0 {
            write_sampled_quad_batch(
                cache, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf, pending, alpha_byte,
            );
        }
        cache.dirty_color |= row_range_mask((y0 - tile.y) as usize, (y1 - tile.y) as usize);
    }

    /// Loads two horizontally adjacent 2x2 depth quads from the cache: two row loads
    /// replace eight scalar loads, then two shuffles split them back into `[TL, TR, BL, BR]`.
    #[inline(always)]
    fn load_depth_pair(&self, qx: i32, qy: i32) -> Option<(Lane4, Lane4)> {
        let Some(cache) = self.cache.as_ref() else {
            let buf = self.target.depth.as_ref()?;
            let width = self.target.width as usize;
            let height = self.target.height as usize;
            if qx < 0 || qy < 0 {
                return None;
            }
            let (qxu, qyu) = (qx as usize, qy as usize);
            if qxu + 3 >= width || qyu + 1 >= height {
                return None;
            }
            let idx = qyu * width + qxu;
            let top = buf.get(idx..idx + 4)?;
            let bot = buf.get(idx + width..idx + width + 4)?;
            return Some((
                Lane4::from_f32s(top[0], top[1], bot[0], bot[1]),
                Lane4::from_f32s(top[2], top[3], bot[2], bot[3]),
            ));
        };
        let tile = *self.tile;
        let idx = (qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize;
        let Some(&[a, b, c, d]) = cache.depth.get(idx..idx + 4) else {
            return None;
        };
        let top = Lane4::from_f32s(a, b, c, d);
        let bot_idx = idx + TILE_STRIDE;
        let Some(&[e, f, g, h]) = cache.depth.get(bot_idx..bot_idx + 4) else {
            return None;
        };
        let bot = Lane4::from_f32s(e, f, g, h);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let a = Lane4(i8x16_shuffle::<
                0,
                1,
                2,
                3,
                4,
                5,
                6,
                7,
                16,
                17,
                18,
                19,
                20,
                21,
                22,
                23,
            >(top.0, bot.0));
            let b = Lane4(i8x16_shuffle::<
                8,
                9,
                10,
                11,
                12,
                13,
                14,
                15,
                24,
                25,
                26,
                27,
                28,
                29,
                30,
                31,
            >(top.0, bot.0));
            Some((a, b))
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let t = top.to_f32s();
            let d = bot.to_f32s();
            Some((
                Lane4::from_f32s(t[0], t[1], d[0], d[1]),
                Lane4::from_f32s(t[2], t[3], d[2], d[3]),
            ))
        }
    }

    /// Cold fallback for `load_depth_pair` when either quad crosses the tile edge.
    #[cold]
    #[inline(never)]
    fn load_depth_pair_fallback(&self, qx: i32, qy: i32) -> (Lane4, Lane4) {
        (
            self.load_depth_quad(qx, qy),
            self.load_depth_quad(qx + 2, qy),
        )
    }

    /// Loads a 2x2 depth quad whose four pixels the caller proved lie inside the tile.
    #[inline(always)]
    fn load_depth_quad_interior(&self, qx: i32, qy: i32) -> Lane4 {
        let Some(cache) = self.cache.as_ref() else {
            return self.load_depth_quad(qx, qy);
        };
        let tile = *self.tile;
        let idx = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
        let a = cache.depth[idx];
        let b = cache.depth[(idx + 1) & TILE_MASK];
        let c = cache.depth[(idx + TILE_STRIDE) & TILE_MASK];
        let d = cache.depth[(idx + TILE_STRIDE + 1) & TILE_MASK];
        Lane4::from_f32s(a, b, c, d)
    }

    /// Read-only early-Z interior depth load: the cache is always present on that path.
    #[inline(always)]
    fn load_depth_quad_cache_interior(&self, qx: i32, qy: i32) -> Lane4 {
        let Some(cache) = self.cache.as_ref() else {
            return self.zless.one;
        };
        let tile = *self.tile;
        let idx = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
        Lane4::from_f32s(
            cache.depth[idx],
            cache.depth[(idx + 1) & TILE_MASK],
            cache.depth[(idx + TILE_STRIDE) & TILE_MASK],
            cache.depth[(idx + TILE_STRIDE + 1) & TILE_MASK],
        )
    }

    /// Boundary fallback for the read-only early-Z walk, outlined so its checks stay cold.
    #[cold]
    #[inline(never)]
    fn load_depth_quad_cache_boundary(&self, qx: i32, qy: i32) -> Lane4 {
        self.load_depth_quad(qx, qy)
    }

    /// Loads the 2x2 depth quad `[TL, TR, BL, BR]` from the tile cache.
    #[inline(always)]
    fn load_depth_quad(&self, qx: i32, qy: i32) -> Lane4 {
        let Some(cache) = self.cache.as_ref() else {
            let Some(buf) = self.target.depth.as_ref() else {
                return self.zless.one;
            };
            let width = self.target.width as usize;
            let height = self.target.height as usize;
            let load = |x: i32, y: i32| -> f32 {
                if x < 0 || y < 0 {
                    return 1.0;
                }
                let (xu, yu) = (x as usize, y as usize);
                if xu >= width || yu >= height {
                    return 1.0;
                }
                buf.get(yu * width + xu).copied().unwrap_or(1.0)
            };
            return Lane4::from_f32s(
                load(qx, qy),
                load(qx + 1, qy),
                load(qx, qy + 1),
                load(qx + 1, qy + 1),
            );
        };
        let tile = *self.tile;
        let col = qx - tile.x;
        let row = qy - tile.y;
        let stride = TILE_STRIDE;
        if col >= 0 && row >= 0 && col + 1 < TILE_SIZE && row + 1 < TILE_SIZE {
            let idx = row as usize * stride + col as usize;
            if let (Some(&[a, b]), Some(&[c, d])) = (
                cache.depth.get(idx..idx + 2),
                cache.depth.get(idx + stride..idx + stride + 2),
            ) {
                return Lane4::from_f32s(a, b, c, d);
            }
            let idx = idx & TILE_MASK;
            Lane4::from_f32s(
                cache.depth[idx],
                cache.depth[(idx + 1) & TILE_MASK],
                cache.depth[(idx + stride) & TILE_MASK],
                cache.depth[(idx + stride + 1) & TILE_MASK],
            )
        } else {
            // Out-of-tile lanes are masked by the caller, so fold their coordinates back
            // into the tile with the row/column mask instead of clamp constants.
            let load = |dx: i32, dy: i32| {
                let c = ((col + dx) as usize) & (TILE_SIZE as usize - 1);
                let r = ((row + dy) as usize) & (TILE_SIZE as usize - 1);
                cache.depth[(r * stride + c) & TILE_MASK]
            };
            Lane4::from_f32s(load(0, 0), load(1, 0), load(0, 1), load(1, 1))
        }
    }

    /// Path B: commits one quad without the VM, interpolating only used varyings.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn fast_quad(
        &mut self,
        tri: &PreparedTri,
        trivial: TrivialFragment,
        px: [i32; 4],
        py: [i32; 4],
        w1: Lane4,
        w2: Lane4,
        iwc: &Triple,
        zs: &[f32; 4],
        ok_bits: u32,
    ) {
        let ctx = self.ctx;
        let count = ctx.color_outputs.min(1);
        match trivial {
            TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. } => {
                let color = ctx.fast_rgba.unwrap_or([0.0; 4]);
                let packed = ctx.fast_packed.unwrap_or([0; 4]);
                for i in 0..4 {
                    if ok_bits & (1 << i) == 0 {
                        continue;
                    }
                    let depth = sanitize_depth(zs[i]);
                    self.commit_px_fast(
                        px[i],
                        py[i],
                        depth,
                        tri.front_facing,
                        color,
                        packed,
                        count,
                    );
                }
            }
            TrivialFragment::VaryingColor { varying_slot } => {
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w_of(iwc, w1, w2));
                let pw1 = w1.mul(inv_inv_w);
                let pw2 = w2.mul(inv_inv_w);
                let s = varying_slot as usize;
                let base = tri.vary_base;
                let ch: [[f32; 4]; 4] = core::array::from_fn(|c| {
                    interp_varying(self.vary, base, s + c, pw1, pw2).to_f32s()
                });
                for i in 0..4 {
                    if ok_bits & (1 << i) == 0 {
                        continue;
                    }
                    let color = [ch[0][i], ch[1][i], ch[2][i], ch[3][i]];
                    let depth = sanitize_depth(zs[i]);
                    let packed = force_alpha_packed(pack_u8x4(color), ctx.force_opaque_alpha);
                    self.commit_px_fast(
                        px[i],
                        py[i],
                        depth,
                        tri.front_facing,
                        color,
                        packed,
                        count,
                    );
                }
            }
            TrivialFragment::Sampled2D {
                sampler_slot,
                uv_varying_slot,
            } => {
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w_of(iwc, w1, w2));
                let pw1 = w1.mul(inv_inv_w);
                let pw2 = w2.mul(inv_inv_w);
                let s = uv_varying_slot as usize;
                let base = tri.vary_base;
                let u = interp_varying(self.vary, base, s, pw1, pw2);
                let v = interp_varying(self.vary, base, s + 1, pw1, pw2);
                let sampled = ctx.samplers.sample_2d(sampler_slot, u, v);
                let ch: [[f32; 4]; 4] = core::array::from_fn(|c| sampled[c].to_f32s());
                for i in 0..4 {
                    if ok_bits & (1 << i) == 0 {
                        continue;
                    }
                    let color = [ch[0][i], ch[1][i], ch[2][i], ch[3][i]];
                    let depth = sanitize_depth(zs[i]);
                    let packed = force_alpha_packed(pack_u8x4(color), ctx.force_opaque_alpha);
                    self.commit_px_fast(
                        px[i],
                        py[i],
                        depth,
                        tri.front_facing,
                        color,
                        packed,
                        count,
                    );
                }
            }
        }
    }

    /// Tiny dispatcher: the opaque fast path stays here, secondary paths are cold calls.
    /// The `sink` write through `self` makes the optimizer treat the call as modifying
    /// `ZlessTri`, so quad loops reload its per-triangle vectors instead of spilling them
    /// across the call; `sink` is never read.
    #[inline(never)]
    fn flush(&mut self) {
        debug_assert_eq!(
            self.batch.vrs_stage_len, 0,
            "VRS stage must be flushed before flush"
        );
        self.zless.sink = self.zless.sink.wrapping_add(1);
        if self.vrs && self.batch.vrs_quads == 0 {
            self.batch.multi_tri = false;
            return;
        }
        if !self.vrs && self.batch.quads == 0 {
            self.batch.multi_tri = false;
            return;
        }
        let ctx = self.ctx;
        let cov = self.batch.cov;
        let early = self.batch.early_ok;
        let front = self.batch.front;
        // A depth-only kernel writes the early-Z depth and no color at all.
        let depth_only = matches!(self.native_kernel, Some(NativeFragKernel::DepthOnly));
        if self.vrs || depth_only {
            let code = usize::from(!self.vrs);
            EARLY_COLD_FLUSH[code](self, cov, early, front);
            self.reset_batch();
            return;
        }
        // Opaque cached draws only need the lanes that passed early-Z, so the shader
        // result is packed straight into the tile with no MRT unpack.
        let opaque_path = self.fast_opaque || self.opaque_untested || self.native_pack;
        let write_mask = cov & early;
        if opaque_path && write_mask == 0 {
            self.reset_batch();
            return;
        }
        let alive = self.exec_frag(cov, front);
        if self.f32_flush_kind != 0 {
            let code = usize::from(self.f32_flush_kind == 2);
            F32_TARGET_FLUSH[code](self, cov, early, front);
            self.reset_batch();
            return;
        }
        let lequal = usize::from(self.lequal);
        if opaque_path {
            HOT_FLUSH[lequal](self, write_mask, early, front);
            self.reset_batch();
            return;
        }
        let alive_bits = if ctx.uses_discard {
            alive_bitmask(cov, alive)
        } else {
            cov
        };
        if self.blend_fast != BlendFastKind::None {
            // Discard defers the depth test to this flush; otherwise early-Z already ran.
            let write_mask = if ctx.uses_discard {
                alive_bits
            } else {
                alive_bits & early
            };
            if write_mask != 0 {
                HOT_FLUSH[2 | lequal](self, write_mask, early, front);
            }
            self.reset_batch();
            return;
        }
        let discard = self.cache.is_some() && ctx.uses_discard && discard_cached_commit(ctx);
        let single = ctx.color_outputs <= 1;
        if discard {
            HOT_FLUSH[4 | lequal](self, alive_bits, early, front);
            self.reset_batch();
            return;
        }
        if single && !ctx.frag_depth {
            HOT_FLUSH[6 | lequal](self, alive_bits, early, front);
            self.reset_batch();
            return;
        }
        let code = if ctx.frag_depth {
            usize::from(!single)
        } else {
            2
        };
        LATE_COLD_FLUSH[code](self, alive_bits, early, front);
        self.reset_batch();
    }

    /// 2x2 VRS flush: one shader invocation shaded 16 quad centres; each centre colour is
    /// broadcast to every covered pixel of its quad, with full-resolution depth writes.
    #[inline(never)]
    fn flush_vrs(&mut self) {
        let tile = *self.tile;
        let n = self.batch.vrs_quads.min(VRS_QUADS);
        let cov = self.batch.cov;
        let front = self.batch.front;
        self.exec_vrs(cov, front);
        let write_depth = self.flush_write_depth;
        let kind = self.blend_fast;
        let alpha_or = self.flush_alpha_or;
        // The bound is only tightened from blocks this draw completely overwrote, so the
        // written pixels and their highest depth are tracked per block and merged below.
        let track = write_depth && self.hiz_track;
        if self.cache.is_none() {
            if self.f32_flush_kind != 0 {
                VRS_F32_FLUSH[usize::from(self.f32_flush_kind == 2)](self);
            }
            return;
        }
        let rows = self.batch.vrs_rows;
        self.ensure_color_rows(rows);
        {
            let batch = &*self.batch;
            let Some(cache) = self.cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut self.hiz.written;
            let hiz_written_z = &mut self.hiz.written_z;
            let code = usize::from(kind != BlendFastKind::None);
            let tainted = VRS_CACHE_FLUSH[code](
                cache,
                batch,
                tile.x,
                tile.y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            );
            cache.dirty_color |= rows;
            if write_depth {
                cache.dirty_depth |= rows;
            }
            if track {
                if tainted {
                    self.hiz.tainted = true;
                    cache.hiz_valid = false;
                } else if cache.hiz_valid {
                    for b in 0..16 {
                        if hiz_written[b] == u64::MAX {
                            cache.hiz_max[b] = cache.hiz_max[b].min(hiz_written_z[b]);
                        }
                    }
                }
            }
        }
    }

    /// Batched single-attachment `Rgba32F` flush: writes four pixels per quad straight
    /// into the float plane, adding the destination for additive blends.
    #[inline(never)]
    fn flush_f32_target_quads(&mut self, write_mask: u32, additive: bool) {
        let ctx = self.ctx;
        let force = ctx.force_opaque_alpha;
        let write_depth = self.flush_write_depth;
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        #[cfg(test)]
        {
            self.f32_fast_flushes += 1;
        }
        let batch = &*self.batch;
        let RenderTarget { colors, depth, .. } = &mut *self.target;
        let Some(Some(ColorPlane::Rgba32F(floats))) = colors.get_mut(0) else {
            return;
        };
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (write_mask >> (ql * 4)) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let sr = batch.outs[0][0].0[ql];
            let sg = batch.outs[0][1].0[ql];
            let sb = batch.outs[0][2].0[ql];
            let sa = batch.outs[0][3].0[ql];
            let zs = if write_depth {
                sanitize_depth_lane(batch.depth[ql]).to_f32s()
            } else {
                [0.0; 4]
            };
            if qm == 0xF
                && px0 >= 0
                && py0 >= 0
                && (px0 as usize) + 1 < width
                && (py0 as usize) + 1 < height
            {
                let top = (py0 as usize * width + px0 as usize) * 4;
                let bot = ((py0 as usize + 1) * width + px0 as usize) * 4;
                let [c0, c1, c2, c3] = Lane4::transpose4([sr, sg, sb, sa]);
                if additive {
                    let write_row = |dst: &mut [f32], first: Lane4, second: Lane4| {
                        let p0 = first.add(Lane4::from_f32s(dst[0], dst[1], dst[2], dst[3]));
                        let p1 = second.add(Lane4::from_f32s(dst[4], dst[5], dst[6], dst[7]));
                        let mut a = p0.to_f32s();
                        let mut b = p1.to_f32s();
                        if force {
                            a[3] = 1.0;
                            b[3] = 1.0;
                        }
                        dst[0..4].copy_from_slice(&a);
                        dst[4..8].copy_from_slice(&b);
                    };
                    if let Some(dst) = floats.get_mut(top..top + 8) {
                        write_row(dst, c0, c1);
                    }
                    if let Some(dst) = floats.get_mut(bot..bot + 8) {
                        write_row(dst, c2, c3);
                    }
                } else {
                    let mut px = [c0.to_f32s(), c1.to_f32s(), c2.to_f32s(), c3.to_f32s()];
                    if force {
                        for pixel in &mut px {
                            pixel[3] = 1.0;
                        }
                    }
                    if let Some(dst) = floats.get_mut(top..top + 8) {
                        dst[0..4].copy_from_slice(&px[0]);
                        dst[4..8].copy_from_slice(&px[1]);
                    }
                    if let Some(dst) = floats.get_mut(bot..bot + 8) {
                        dst[0..4].copy_from_slice(&px[2]);
                        dst[4..8].copy_from_slice(&px[3]);
                    }
                }
                if write_depth {
                    if let Some(buf) = depth.as_mut() {
                        let idx = py0 as usize * width + px0 as usize;
                        for (offset, z) in [
                            (0usize, zs[0]),
                            (1, zs[1]),
                            (width, zs[2]),
                            (width + 1, zs[3]),
                        ] {
                            if let Some(slot) = buf.get_mut(idx + offset) {
                                *slot = z;
                            }
                        }
                    }
                }
                continue;
            }
            for li in 0..4usize {
                if qm & (1 << li) == 0 {
                    continue;
                }
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                    continue;
                }
                let idx = py as usize * width + px as usize;
                let src = [
                    lane_of(sr, li),
                    lane_of(sg, li),
                    lane_of(sb, li),
                    lane_of(sa, li),
                ];
                store_f32_pixel(floats, idx * 4, src, additive, force);
                if write_depth {
                    if let Some(buf) = depth.as_mut() {
                        if let Some(slot) = buf.get_mut(idx) {
                            *slot = zs[li];
                        }
                    }
                }
            }
        }
    }

    /// `Rgba32F` VRS flush: broadcasts each quad centre to its covered pixels and writes
    /// full-resolution depth, adding the destination for additive blends. The opaque and
    /// additive loops are separate monomorphizations so the inner row stores stay branch-free.
    #[inline(never)]
    fn flush_vrs_f32<const ADDITIVE: bool>(&mut self) {
        let ctx = self.ctx;
        let force = ctx.force_opaque_alpha;
        let write_depth = self.flush_write_depth;
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        #[cfg(test)]
        {
            self.f32_fast_flushes += 1;
        }
        let batch = &*self.batch;
        let n = batch.vrs_quads.min(VRS_QUADS);
        let RenderTarget { colors, depth, .. } = &mut *self.target;
        let Some(Some(ColorPlane::Rgba32F(floats))) = colors.get_mut(0) else {
            return;
        };
        let floats = floats.as_mut_slice();
        let mut depth_slice: Option<&mut [f32]> = if write_depth {
            depth.as_deref_mut()
        } else {
            None
        };
        let alpha_mask = if ADDITIVE && force {
            Lane4::from_bits([0, 0, 0, u32::MAX])
        } else {
            Lane4::zero()
        };
        let alpha_one = Lane4::from_bits([0, 0, 0, 1.0f32.to_bits()]);
        if n == 0 {
            return;
        }
        let alpha0 = if force {
            Lane4::splat_f32(1.0)
        } else {
            batch.outs[0][3].0[0]
        };
        let mut colors = Lane4::transpose4([
            batch.outs[0][0].0[0],
            batch.outs[0][1].0[0],
            batch.outs[0][2].0[0],
            alpha0,
        ]);
        for q in 0..n {
            let slot = (q >> 2) & QUAD_MASK;
            let lane = q & 3;
            if lane == 0 && q != 0 {
                let alpha = if force {
                    Lane4::splat_f32(1.0)
                } else {
                    batch.outs[0][3].0[slot]
                };
                colors = Lane4::transpose4([
                    batch.outs[0][0].0[slot],
                    batch.outs[0][1].0[slot],
                    batch.outs[0][2].0[slot],
                    alpha,
                ]);
            }
            let m = vrs_mask_ok(batch.vrs_mask[q]);
            if m == 0 {
                continue;
            }
            let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
            let color = colors[lane];
            let zl = if write_depth {
                sanitize_depth_lane(batch.vrs_depth[q])
            } else {
                Lane4::zero()
            };
            let in_bounds =
                px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
            if m == 0xF && in_bounds {
                let base = py0 as usize * width + px0 as usize;
                if let Some(buf) = depth_slice.as_deref_mut() {
                    let zs = zl.to_f32s();
                    store_depth_row2(buf, base, zs[0], zs[1]);
                    store_depth_row2(buf, base + width, zs[2], zs[3]);
                }
                let top = base * 4;
                let bot = (base + width) * 4;
                if ADDITIVE {
                    add_f32_row_pair(floats, top, color, alpha_mask, alpha_one);
                    add_f32_row_pair(floats, bot, color, alpha_mask, alpha_one);
                } else {
                    let px = color.to_f32s();
                    store_f32_row_pair(floats, top, px);
                    store_f32_row_pair(floats, bot, px);
                }
                continue;
            }
            flush_vrs_f32_partial(
                batch,
                q,
                floats,
                depth_slice.as_deref_mut(),
                width,
                height,
                ADDITIVE,
                force,
            );
        }
    }

    /// Runs the recognized native kernel, falling back to the VM when a slot is missing.
    /// Inlined into the fine flush so a 4-quad batch pays no extra call hop.
    #[inline(always)]
    fn exec_frag(&mut self, cov: u32, front: bool) -> Lane16 {
        if let Some(kernel) = self.native_kernel {
            let ctx = self.ctx;
            let active = mask16(cov);
            if !kernel.uses_discard() && kernel.needs_aux() {
                if self.exec_frag_aux(kernel, cov) {
                    #[cfg(test)]
                    {
                        self.native_evals += 1;
                    }
                    return active;
                }
            } else {
                let Batch {
                    fs_in,
                    outs,
                    tape_regs,
                    ..
                } = &mut *self.batch;
                if kernel.uses_discard() {
                    let mut discard_mask = 0u16;
                    if kernel.eval_color_discard(
                        fs_in.as_slice(),
                        ctx.fs_uniforms,
                        ctx.samplers,
                        active,
                        &mut outs[..],
                        &mut discard_mask,
                        tape_regs,
                    ) {
                        #[cfg(test)]
                        {
                            self.native_evals += 1;
                        }
                        return mask16(cov & !u32::from(discard_mask));
                    }
                } else if kernel.eval_color(
                    fs_in.as_slice(),
                    ctx.fs_uniforms,
                    ctx.samplers,
                    active,
                    &mut outs[..],
                    tape_regs,
                ) {
                    #[cfg(test)]
                    {
                        self.native_evals += 1;
                    }
                    return active;
                }
            }
        }
        self.exec(cov, front)
    }

    /// Native kernel path for a tape that reads fragment builtins or derivatives. Outlined so
    /// the common flush keeps its frame and call sites unchanged.
    #[inline(never)]
    fn exec_frag_aux(&mut self, kernel: &NativeFragKernel, cov: u32) -> bool {
        let ctx = self.ctx;
        let active = mask16(cov);
        let Batch {
            fs_in,
            outs,
            tape_regs,
            frag_x,
            frag_y,
            ..
        } = &mut *self.batch;
        let aux = TapeAux {
            frag_x: &*frag_x,
            frag_y: &*frag_y,
            deriv_scale: 1.0,
        };
        kernel.eval_color_ctx(
            fs_in.as_slice(),
            ctx.fs_uniforms,
            ctx.samplers,
            active,
            &mut outs[..],
            tape_regs,
            Some(&aux),
        )
    }

    /// VRS sibling of `exec_frag`: a coarse batch samples through the biased LOD wrapper, so
    /// a mipmapped native kernel keeps the same half-derivative scale the VM would see.
    #[inline(never)]
    fn exec_vrs(&mut self, cov: u32, front: bool) {
        if let Some(kernel) = self.native_kernel {
            if !matches!(kernel, NativeFragKernel::DepthOnly) && !kernel.uses_discard() {
                let ctx = self.ctx;
                let coarse =
                    (self.vrs && self.vrs_coarse).then(|| CoarseLodSampler::new(ctx.samplers));
                let samplers: &dyn TextureSampler = match &coarse {
                    Some(coarse) => coarse,
                    None => ctx.samplers,
                };
                let Batch {
                    fs_in,
                    outs,
                    tape_regs,
                    ..
                } = &mut *self.batch;
                if kernel.eval_color(
                    fs_in.as_slice(),
                    ctx.fs_uniforms,
                    samplers,
                    mask16(cov),
                    &mut outs[..],
                    tape_regs,
                ) {
                    #[cfg(test)]
                    {
                        self.native_evals += 1;
                    }
                    return;
                }
            }
        }
        let _ = self.exec(cov, front);
    }

    /// Depth-only flush: writes the early-Z depth for the covered, passed lanes.
    #[inline(never)]
    fn flush_native_depth(&mut self, write_mask: u32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        if !(ctx.state.depth.test_enabled && ctx.state.depth.write_mask && ctx.has_depth) {
            return;
        }
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (write_mask >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            let zs = sanitize_depth_lane(self.batch.depth[ql]).to_f32s();
            let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                cache.depth[idx] = z0;
                cache.depth[(idx + 1) & TILE_MASK] = z1;
                cache.depth[(idx + TILE_STRIDE) & TILE_MASK] = z2;
                cache.depth[(idx + TILE_STRIDE + 1) & TILE_MASK] = z3;
                cache.mark_depth_quad(idx);
                continue;
            }
            let mut m = qm;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let px_i = px0 + (li as i32 & 1);
                let py_i = py0 + (li as i32 >> 1);
                let at =
                    ((py_i - tile.y) as usize * TILE_STRIDE + (px_i - tile.x) as usize) & TILE_MASK;
                cache.depth[at] = match li {
                    0 => z0,
                    1 => z1,
                    2 => z2,
                    _ => z3,
                };
                cache.mark_depth(at);
            }
        }
    }

    /// Runs the fragment stage for the queued quads and returns the surviving lanes.
    fn exec(&mut self, cov: u32, front: bool) -> Lane16 {
        let ctx = self.ctx;
        // A coarse VRS batch packs 4x4 super-quad centres, so implicit LOD needs the -1 bias
        // and an explicit derivative must halve its two-pixel lane difference.
        let coarse = (self.vrs && self.vrs_coarse).then(|| CoarseLodSampler::new(ctx.samplers));
        self.vm
            .set_deriv_scale(if coarse.is_some() { 0.5 } else { 1.0 });
        let samplers: &dyn TextureSampler = match &coarse {
            Some(coarse) => coarse,
            None => ctx.samplers,
        };
        let mask = ctx.builtin_mask;
        if mask != 0 {
            if mask & (1 << builtin_id::FRAG_COORD_X) != 0 {
                self.batch.builtins.frag_coord_x = Lane16(self.batch.frag_x);
            }
            if mask & (1 << builtin_id::FRAG_COORD_Y) != 0 {
                self.batch.builtins.frag_coord_y = Lane16(self.batch.frag_y);
            }
            if mask & (1 << builtin_id::FRAG_COORD_Z) != 0 {
                self.batch.builtins.frag_coord_z = Lane16(self.batch.depth);
            }
            if mask & (1 << builtin_id::FRAG_COORD_W) != 0 {
                self.batch.builtins.frag_coord_w = Lane16(self.batch.inv_w);
            }
            if mask & (1 << builtin_id::FRONT_FACING) != 0 {
                self.batch.builtins.front_facing = if front {
                    Lane16::all_ones()
                } else {
                    Lane16::zero()
                };
            }
            // Point coords stay zero unless `draw_points` filled the quad slots.
            if mask & (1 << builtin_id::POINT_COORD_X) != 0 {
                self.batch.builtins.point_coord_x = Lane16(self.batch.pc_x);
            }
            if mask & (1 << builtin_id::POINT_COORD_Y) != 0 {
                self.batch.builtins.point_coord_y = Lane16(self.batch.pc_y);
            }
        }
        if !self.vm_ready {
            self.vm
                .init_draw(&ctx.program.fs, ctx.fs_uniforms, samplers);
            self.vm_ready = true;
        }
        let Batch {
            fs_in,
            outs,
            builtins,
            zero_builtins,
            ..
        } = &mut *self.batch;
        // A shader with no builtin load never reads the table, so the cached zero copy is free.
        let table: &FragmentBuiltins = if mask != 0 { builtins } else { zero_builtins };
        self.vm.exec_fragment(
            &ctx.program.fs,
            ctx.fs_uniforms,
            samplers,
            table,
            fs_in.as_slice(),
            mask16(cov),
            &mut outs[..],
        )
    }

    /// Clears the queued quads while keeping the reusable batch buffers.
    #[inline(always)]
    fn reset_batch(&mut self) {
        self.batch.quads = 0;
        self.batch.vrs_quads = 0;
        self.batch.vrs_rows = 0;
        self.batch.rows = 0;
        self.batch.vrs_stage_start = 0;
        self.batch.vrs_stage_len = 0;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
        self.batch.multi_tri = false;
    }

    /// Opaque single-output path: packs all four channels per quad and skips dead lanes.
    #[inline(never)]
    fn flush_opaque(&mut self, write_mask: u32) {
        let tile = *self.tile;
        let write_depth = self.flush_write_depth;
        let alpha_or = self.flush_alpha_or;
        if self.cache.is_none() {
            return;
        }
        let rows = self.batch.rows;
        self.ensure_color_rows(rows);
        let Some(cache) = self.cache.as_deref_mut() else {
            return;
        };
        let batch = &*self.batch;
        let TileCache {
            color,
            depth,
            dirty_color,
            dirty_depth,
            ..
        } = cache;
        let mut dirty_c = *dirty_color;
        let mut dirty_d = *dirty_depth;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (write_mask >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
            );
            let p0 = or_packed_px(p0, alpha_or);
            let p1 = or_packed_px(p1, alpha_or);
            let p2 = or_packed_px(p2, alpha_or);
            let p3 = or_packed_px(p3, alpha_or);
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let (z0, z1, z2, z3) = if write_depth {
                let zs = sanitize_depth_lane(batch.depth[ql]).to_f32s();
                (zs[0], zs[1], zs[2], zs[3])
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                if write_depth {
                    depth[idx] = z0;
                    depth[(idx + 1) & TILE_MASK] = z1;
                    depth[(idx + TILE_STRIDE) & TILE_MASK] = z2;
                    depth[(idx + TILE_STRIDE + 1) & TILE_MASK] = z3;
                    dirty_d |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
                }
                color[idx] = p0;
                color[(idx + 1) & TILE_MASK] = p1;
                color[(idx + TILE_STRIDE) & TILE_MASK] = p2;
                color[(idx + TILE_STRIDE + 1) & TILE_MASK] = p3;
                dirty_c |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
                continue;
            }
            let row0 = (py0 - tile.y) * TILE_STRIDE as i32;
            let row1 = (py0 + 1 - tile.y) * TILE_STRIDE as i32;
            let at0 = (row0 + (px0 - tile.x)) as usize & TILE_MASK;
            let at1 = (row0 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            let at2 = (row1 + (px0 - tile.x)) as usize & TILE_MASK;
            let at3 = (row1 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            if qm & 1 != 0 {
                if write_depth {
                    depth[at0] = z0;
                    dirty_d |= row_mask(at0);
                }
                color[at0] = p0;
                dirty_c |= row_mask(at0);
            }
            if qm & 2 != 0 {
                if write_depth {
                    depth[at1] = z1;
                    dirty_d |= row_mask(at1);
                }
                color[at1] = p1;
                dirty_c |= row_mask(at1);
            }
            if qm & 4 != 0 {
                if write_depth {
                    depth[at2] = z2;
                    dirty_d |= row_mask(at2);
                }
                color[at2] = p2;
                dirty_c |= row_mask(at2);
            }
            if qm & 8 != 0 {
                if write_depth {
                    depth[at3] = z3;
                    dirty_d |= row_mask(at3);
                }
                color[at3] = p3;
                dirty_c |= row_mask(at3);
            }
        }
        *dirty_color = dirty_c;
        *dirty_depth = dirty_d;
    }

    /// Runtime-indexed blend flush dispatch so each fixed-point family keeps its own
    /// compact, monomorphic quad loop and the generic fallback stays out of line.
    #[inline(never)]
    fn flush_alpha_blend_cached(&mut self, write_mask: u32) {
        let idx = {
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                if self.flush_vrs_2x2 {
                    blend_fixed_code(self.blend_fast).map_or(6, usize::from)
                } else {
                    6
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            {
                let _ = self.flush_vrs_2x2;
                6
            }
        };
        BLEND_CACHED_FLUSH[idx](self, write_mask);
    }

    /// 4-wide alpha blend into the loaded tile cache: one SIMD formula per quad, with
    /// destination pixels read and written in place so painter's order survives. `div_255`
    /// turns the destination bytes into f32, so the flush issues no vector divides.
    #[inline(never)]
    fn flush_alpha_blend_cached_impl<const FIXED: bool, const KIND: u8>(
        &mut self,
        write_mask: u32,
    ) {
        let tile = *self.tile;
        let kind = self.blend_fast;
        let depth_test = self.flush_depth_test;
        let write_depth = self.flush_write_depth;
        let func = self.flush_depth_func;
        let alpha_or = self.flush_alpha_or;
        if self.cache.is_none() {
            return;
        }
        let mut rows = 0u32;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (write_mask >> (ql * 4)) & 0xF;
            if qm != 0 {
                rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
            }
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let mut dirty_c = 0u32;
        let mut dirty_d = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let mut qm = (write_mask >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let col0 = (px0 - tile.x).clamp(0, TILE_SIZE - 1) as usize;
            let col1 = (px0 + 1 - tile.x).clamp(0, TILE_SIZE - 1) as usize;
            let row0 = (py0 - tile.y).clamp(0, TILE_SIZE - 1) as usize;
            let row1 = (py0 + 1 - tile.y).clamp(0, TILE_SIZE - 1) as usize;
            let at0 = row0 * TILE_STRIDE + col0;
            let at1 = row0 * TILE_STRIDE + col1;
            let at2 = row1 * TILE_STRIDE + col0;
            let at3 = row1 * TILE_STRIDE + col1;
            let zl = if depth_test {
                sanitize_depth_lane(batch.depth[ql])
            } else {
                Lane4::zero()
            };
            let (z0, z1, z2, z3) = if write_depth {
                let zs = zl.to_f32s();
                (zs[0], zs[1], zs[2], zs[3])
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            // A discard draw deferred its depth test to this flush; the others re-check
            // against the same cache values early-Z saw, so both stay bit-identical.
            if depth_test {
                let cur = Lane4::from_f32s(
                    cache.depth[at0],
                    cache.depth[at1],
                    cache.depth[at2],
                    cache.depth[at3],
                );
                let pass = match func {
                    CompareFunc::Less => zl.lt(cur),
                    CompareFunc::Lequal => zl.le(cur),
                    CompareFunc::Equal => zl.eq(cur),
                    CompareFunc::Greater => zl.gt(cur),
                    CompareFunc::Gequal => zl.ge(cur),
                    _ => Lane4::all_ones(),
                };
                qm &= pass.bitmask();
                if qm == 0 {
                    continue;
                }
            }
            if write_depth {
                if qm == 0xF {
                    cache.depth[at0] = z0;
                    cache.depth[at1] = z1;
                    cache.depth[at2] = z2;
                    cache.depth[at3] = z3;
                    dirty_d |= row_mask(at0) | row_mask((at0 + TILE_STRIDE) & TILE_MASK);
                } else {
                    if qm & 1 != 0 {
                        cache.depth[at0] = z0;
                        dirty_d |= row_mask(at0);
                    }
                    if qm & 2 != 0 {
                        cache.depth[at1] = z1;
                        dirty_d |= row_mask(at1);
                    }
                    if qm & 4 != 0 {
                        cache.depth[at2] = z2;
                        dirty_d |= row_mask(at2);
                    }
                    if qm & 8 != 0 {
                        cache.depth[at3] = z3;
                        dirty_d |= row_mask(at3);
                    }
                }
            }
            let dst = [
                cache.color[at0],
                cache.color[at1],
                cache.color[at2],
                cache.color[at3],
            ];
            let sr = batch.outs[0][0].0[ql];
            let sg = batch.outs[0][1].0[ql];
            let sb = batch.outs[0][2].0[ql];
            let sa = batch.outs[0][3].0[ql];
            let [p0, p1, p2, p3] = {
                #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                {
                    if FIXED && src_lanes_in_unit(sr, sg, sb, sa) {
                        blend_cached_fixed_quad_const::<KIND>(sr, sg, sb, sa, dst)
                    } else {
                        blend_cached_generic_quad(kind, false, sr, sg, sb, sa, dst)
                    }
                }
                #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                {
                    let _ = (FIXED, KIND, sr, sg, sb, sa);
                    blend_cached_generic_quad(kind, false, sr, sg, sb, sa, dst)
                }
            };
            let p0 = or_packed_px(p0, alpha_or);
            let p1 = or_packed_px(p1, alpha_or);
            let p2 = or_packed_px(p2, alpha_or);
            let p3 = or_packed_px(p3, alpha_or);
            if qm == 0xF {
                cache.color[at0] = p0;
                cache.color[at1] = p1;
                cache.color[at2] = p2;
                cache.color[at3] = p3;
                dirty_c |= row_mask(at0) | row_mask((at0 + TILE_STRIDE) & TILE_MASK);
            } else {
                if qm & 1 != 0 {
                    cache.color[at0] = p0;
                    dirty_c |= row_mask(at0);
                }
                if qm & 2 != 0 {
                    cache.color[at1] = p1;
                    dirty_c |= row_mask(at1);
                }
                if qm & 4 != 0 {
                    cache.color[at2] = p2;
                    dirty_c |= row_mask(at2);
                }
                if qm & 8 != 0 {
                    cache.color[at3] = p3;
                    dirty_c |= row_mask(at3);
                }
            }
        }
        cache.dirty_color |= dirty_c;
        cache.dirty_depth |= dirty_d;
    }

    /// Discard + opaque tile-cache draw: inline depth test, then packed bytes. The caller
    /// already proved no stencil or blend, a full color mask, and a single output.
    #[inline(never)]
    fn flush_discard_cached(&mut self, alive_bits: u32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let test = ctx.state.depth.test_enabled && ctx.has_depth;
        let write_depth = test && ctx.state.depth.write_mask;
        let func = ctx.state.depth.func;
        let lequal = func == CompareFunc::Lequal;
        let simd_test = test && matches!(func, CompareFunc::Less | CompareFunc::Lequal);
        let alpha_or = if ctx.force_opaque_alpha {
            0xFF00_0000
        } else {
            0
        };
        if self.cache.is_none() {
            return;
        }
        let mut rows = 0u32;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (alive_bits >> (ql * 4)) & 0xF;
            if qm != 0 {
                rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
            }
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let mut full_quads = 0usize;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (alive_bits >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let zl = sanitize_depth_lane(batch.depth[ql]);
            let zs = zl.to_f32s();
            let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
            if !ctx.force_opaque_alpha && qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                let at1 = (idx + 1) & TILE_MASK;
                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                let at3 = (idx + TILE_STRIDE + 1) & TILE_MASK;
                let pass = if simd_test {
                    let cur = Lane4::from_f32s(
                        cache.depth[idx],
                        cache.depth[at1],
                        cache.depth[at2],
                        cache.depth[at3],
                    );
                    if lequal { zl.le(cur) } else { zl.lt(cur) }.all_true()
                } else if test {
                    func.test_f32(z0, cache.depth[idx])
                        && func.test_f32(z1, cache.depth[at1])
                        && func.test_f32(z2, cache.depth[at2])
                        && func.test_f32(z3, cache.depth[at3])
                } else {
                    true
                };
                if pass {
                    if write_depth {
                        cache.depth[idx] = z0;
                        cache.depth[at1] = z1;
                        cache.depth[at2] = z2;
                        cache.depth[at3] = z3;
                        cache.mark_depth_quad(idx);
                    }
                    cache.color[idx] = p0;
                    cache.color[at1] = p1;
                    cache.color[at2] = p2;
                    cache.color[at3] = p3;
                    cache.mark_color_quad(idx);
                    full_quads += 1;
                    continue;
                }
            }
            let mut m = qm;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let px_i = px0 + (li as i32 & 1);
                let py_i = py0 + (li as i32 >> 1);
                let at =
                    ((py_i - tile.y) as usize * TILE_STRIDE + (px_i - tile.x) as usize) & TILE_MASK;
                let z = match li {
                    0 => z0,
                    1 => z1,
                    2 => z2,
                    _ => z3,
                };
                if test && !func.test_f32(z, cache.depth[at]) {
                    continue;
                }
                if write_depth {
                    cache.depth[at] = z;
                    cache.mark_depth(at);
                }
                let p = match li {
                    0 => p0,
                    1 => p1,
                    2 => p2,
                    _ => p3,
                };
                cache.color[at] = p;
                cache.mark_color(at);
            }
        }
        #[cfg(test)]
        {
            self.discard_full_quads += full_quads;
        }
        #[cfg(not(test))]
        {
            let _ = full_quads;
        }
    }

    /// General single-output path: unpacks one output per quad, never the full MRT array.
    #[inline(never)]
    fn flush_single(&mut self, alive_bits: u32, early: u32, front: bool) {
        let ctx = self.ctx;
        if self.cache.is_none()
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0)
            && !ctx.state.stencil.enabled
            && !ctx.state.depth.test_enabled
            && !ctx.frag_depth
            && ctx.state.color_mask == [true; 4]
        {
            let code = if !ctx.state.blend.enabled {
                0u8
            } else if let Some(kind) = linear_blend_kind(&ctx.state.blend) {
                match kind {
                    LinearBlendKind::SrcAlpha => 1,
                    LinearBlendKind::AlphaOne => 2,
                    LinearBlendKind::KeepAlpha => 3,
                    LinearBlendKind::Premult => 4,
                    LinearBlendKind::OneOne => 5,
                    LinearBlendKind::SrcAlphaOne => 6,
                }
            } else {
                7
            };
            let mask = if ctx.uses_discard {
                alive_bits
            } else {
                alive_bits & early
            };
            if mask != 0 && RGBA8_TARGET_FLUSH[usize::from(code & 7)](self, mask) {
                return;
            }
        }
        let tile = *self.tile;
        if self.cache.is_some()
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0)
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4]
        {
            self.flush_single_cached_color(alive_bits, early, front);
            return;
        }
        if ctx.writes_color && self.cache.is_some() {
            let mut rows = 0u32;
            for q in 0..self.batch.quads {
                let ql = q & QUAD_MASK;
                let qm = (alive_bits >> (ql * 4)) & 0xF;
                if qm != 0 {
                    rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
                }
            }
            self.ensure_color_rows(rows);
        }
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (alive_bits >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            let mut m = qm;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let lane = (lane0 + li) & (LANES_PER_BATCH - 1);
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                let z = sanitize_depth(lane_of(self.batch.depth[ql], li));
                if ctx.uses_discard {
                    if !self.test_px(px, py, z, front) {
                        continue;
                    }
                } else if early & (1 << lane) == 0 {
                    continue;
                }
                let (cr, cg, cb, ca) = if ctx.writes_color {
                    batch_out_rgba(self.batch, 0, lane)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };
                self.commit_px_color(px, py, z, front, cr, cg, cb, ca, ctx.color_outputs);
            }
        }
    }

    /// Cached single-output opaque color flush: full color mask, no blend or discard, so the
    /// stencil zpass, depth write, and packed RGBA8 bytes update with no per-pixel dispatch.
    #[inline(never)]
    fn flush_single_cached_color(&mut self, alive_bits: u32, early: u32, front: bool) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let mask_all = alive_bits & early;
        let write_depth = self.flush_write_depth;
        let alpha_or = self.flush_alpha_or;
        let stencil_on = ctx.state.stencil.enabled && ctx.has_stencil;
        let face = *stencil_face(ctx.state, front);
        let stencil_apply = stencil_on && face.write_mask != 0 && face.zpass != StencilOp::Keep;
        if !write_depth && stencil_on && !stencil_apply {
            self.flush_single_cached_stencil_only(mask_all);
            return;
        }
        let rows = self.batch.rows;
        if rows == 0 {
            return;
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let mut dirty_c = 0u32;
        let mut dirty_d = 0u32;
        let mut dirty_s = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (mask_all >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let zs = if write_depth {
                sanitize_depth_lane(batch.depth[ql]).to_f32s()
            } else {
                [0.0; 4]
            };
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                let at1 = (idx + 1) & TILE_MASK;
                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                let at3 = (idx + TILE_STRIDE + 1) & TILE_MASK;
                if write_depth {
                    cache.depth[idx] = zs[0];
                    cache.depth[at1] = zs[1];
                    cache.depth[at2] = zs[2];
                    cache.depth[at3] = zs[3];
                    dirty_d |= row_mask(idx) | row_mask(at2);
                }
                cache.color[idx] = p0;
                cache.color[at1] = p1;
                cache.color[at2] = p2;
                cache.color[at3] = p3;
                dirty_c |= row_mask(idx) | row_mask(at2);
                if stencil_on {
                    dirty_s |= row_mask(idx) | row_mask(at2);
                    if stencil_apply {
                        flush_cached_stencil_masked(cache, &face, px0, py0, tile, 0xF);
                    }
                }
                continue;
            }
            let row0 = (py0 - tile.y) * TILE_STRIDE as i32;
            let row1 = (py0 + 1 - tile.y) * TILE_STRIDE as i32;
            let at0 = (row0 + (px0 - tile.x)) as usize & TILE_MASK;
            let at1 = (row0 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            let at2 = (row1 + (px0 - tile.x)) as usize & TILE_MASK;
            let at3 = (row1 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            if stencil_on {
                dirty_s |= quad_row_mask(py0, tile.y, qm);
                if stencil_apply {
                    flush_cached_stencil_masked(cache, &face, px0, py0, tile, qm);
                }
            }
            if qm & 1 != 0 {
                if write_depth {
                    cache.depth[at0] = zs[0];
                    dirty_d |= row_mask(at0);
                }
                cache.color[at0] = p0;
                dirty_c |= row_mask(at0);
            }
            if qm & 2 != 0 {
                if write_depth {
                    cache.depth[at1] = zs[1];
                    dirty_d |= row_mask(at1);
                }
                cache.color[at1] = p1;
                dirty_c |= row_mask(at1);
            }
            if qm & 4 != 0 {
                if write_depth {
                    cache.depth[at2] = zs[2];
                    dirty_d |= row_mask(at2);
                }
                cache.color[at2] = p2;
                dirty_c |= row_mask(at2);
            }
            if qm & 8 != 0 {
                if write_depth {
                    cache.depth[at3] = zs[3];
                    dirty_d |= row_mask(at3);
                }
                cache.color[at3] = p3;
                dirty_c |= row_mask(at3);
            }
        }
        cache.dirty_color |= dirty_c;
        cache.dirty_depth |= dirty_d;
        cache.dirty_stencil |= dirty_s;
    }

    /// Cached color-only flush for a stencil-tested draw that leaves stencil and depth bytes
    /// unchanged; marks both color and stencil rows dirty exactly like the general commit.
    #[inline(never)]
    fn flush_single_cached_stencil_only(&mut self, mask_all: u32) {
        let tile = *self.tile;
        let alpha_or = self.flush_alpha_or;
        let rows = self.batch.rows;
        if rows == 0 {
            return;
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let mut dirty_c = 0u32;
        let mut dirty_s = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (mask_all >> (ql * 4)) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                cache.color[idx] = p0;
                cache.color[(idx + 1) & TILE_MASK] = p1;
                cache.color[at2] = p2;
                cache.color[(at2 + 1) & TILE_MASK] = p3;
                dirty_c |= row_mask(idx) | row_mask(at2);
                dirty_s |= row_mask(idx) | row_mask(at2);
                continue;
            }
            let row0 = (py0 - tile.y) * TILE_STRIDE as i32;
            let row1 = (py0 + 1 - tile.y) * TILE_STRIDE as i32;
            let at0 = (row0 + (px0 - tile.x)) as usize & TILE_MASK;
            let at1 = (row0 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            let at2 = (row1 + (px0 - tile.x)) as usize & TILE_MASK;
            let at3 = (row1 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            if qm & 1 != 0 {
                cache.color[at0] = p0;
                dirty_c |= row_mask(at0);
                dirty_s |= row_mask(at0);
            }
            if qm & 2 != 0 {
                cache.color[at1] = p1;
                dirty_c |= row_mask(at1);
                dirty_s |= row_mask(at1);
            }
            if qm & 4 != 0 {
                cache.color[at2] = p2;
                dirty_c |= row_mask(at2);
                dirty_s |= row_mask(at2);
            }
            if qm & 8 != 0 {
                cache.color[at3] = p3;
                dirty_c |= row_mask(at3);
                dirty_s |= row_mask(at3);
            }
        }
        cache.dirty_color |= dirty_c;
        cache.dirty_stencil |= dirty_s;
    }

    /// MRT path: reached whenever a draw writes more than one color output. Deferred
    /// passes use it on every draw, so it stays out of the cold section.
    #[inline(never)]
    fn flush_mrt(&mut self, alive_bits: u32, early: u32, front: bool) {
        if self.flush_mrt_opaque(alive_bits, early, front) {
            return;
        }
        MRT_GENERIC[usize::from(front)](self, alive_bits, early, front);
    }

    /// Per-pixel MRT fallback for blended, stencilled, masked, or unsupported-format draws.
    #[inline(never)]
    fn flush_mrt_generic<const FRONT: bool>(&mut self, alive_bits: u32, early: u32) {
        let ctx = self.ctx;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let mut m = (alive_bits >> lane0) & 0xF;
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let lane = (lane0 + li) & (LANES_PER_BATCH - 1);
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                let z = sanitize_depth(lane_of(self.batch.depth[ql], li));
                if ctx.uses_discard {
                    if !self.test_px(px, py, z, FRONT) {
                        continue;
                    }
                } else if early & (1 << lane) == 0 {
                    continue;
                }
                self.commit_px_mrt(px, py, z, FRONT, lane, ctx.color_outputs);
            }
        }
    }

    /// Batched opaque MRT flush for full-mask, non-blended `Rgba32F` or linear `Rgba8`
    /// attachments: writes depth and every output straight into its plane with no per-pixel
    /// attachment dispatch.
    #[inline(never)]
    fn flush_mrt_opaque(&mut self, alive_bits: u32, early: u32, front: bool) -> bool {
        let ctx = self.ctx;
        let count = ctx.color_outputs;
        if ctx.uses_discard
            || ctx.state.stencil.enabled
            || ctx.state.blend.enabled
            || ctx.state.color_mask != [true; 4]
            || ctx.force_opaque_alpha
            || count == 0
            || count > MAX_MRT_OUTPUTS
        {
            return false;
        }
        for i in 0..count {
            let Some(att) = ctx.state.draw_buffers[i] else {
                return false;
            };
            let supported = match self.target.colors.get(att) {
                Some(Some(ColorPlane::Rgba32F(_))) => true,
                Some(Some(ColorPlane::Rgba8(px))) => !px.srgb,
                _ => false,
            };
            if !supported {
                return false;
            }
        }
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        let write_depth =
            ctx.state.depth.test_enabled && ctx.state.depth.write_mask && ctx.has_depth;
        let batch = &*self.batch;
        let RenderTarget { colors, depth, .. } = &mut *self.target;
        let variant = usize::from(front);
        let mut depth_buf: Option<&mut [f32]> = if write_depth {
            depth.as_deref_mut()
        } else {
            None
        };
        if let Some(buf) = depth_buf.as_deref_mut() {
            MRT_DEPTH_LOOP[variant](batch, alive_bits, early, buf, width, height);
        }
        for i in 0..count {
            let Some(att) = ctx.state.draw_buffers[i] else {
                continue;
            };
            match colors.get_mut(att) {
                Some(Some(ColorPlane::Rgba32F(floats))) => {
                    MRT_RGBA32F_LOOP[variant](
                        batch,
                        i,
                        alive_bits,
                        early,
                        floats.as_mut_slice(),
                        width,
                        height,
                    );
                }
                Some(Some(ColorPlane::Rgba8(px))) if !px.srgb => {
                    MRT_RGBA8_LOOP[variant](
                        batch,
                        i,
                        alive_bits,
                        early,
                        &mut px.bytes,
                        width,
                        height,
                    );
                }
                _ => {}
            }
        }
        true
    }

    /// Single-output late-Z path for `gl_FragDepth`: the shader's depth drives the test.
    #[inline(never)]
    fn flush_single_frag_depth(&mut self, alive_bits: u32, front: bool) {
        let ctx = self.ctx;
        let tile = *self.tile;
        if ctx.writes_color && self.cache.is_some() {
            let mut rows = 0u32;
            for q in 0..self.batch.quads {
                let ql = q & QUAD_MASK;
                let qm = (alive_bits >> (ql * 4)) & 0xF;
                if qm != 0 {
                    rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
                }
            }
            self.ensure_color_rows(rows);
        }
        #[cfg(test)]
        let force_scalar = self.force_scalar_frag_depth;
        #[cfg(not(test))]
        let force_scalar = false;
        let fast = !force_scalar
            && !ctx.state.stencil.enabled
            && ctx.has_depth
            && ctx.writes_color
            && ctx.color_outputs == 1
            && !ctx.state.blend.enabled
            && ctx.state.depth.test_enabled
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
            && ctx.state.draw_buffers[0] == Some(0);
        if fast {
            let code = usize::from(self.cache.is_none());
            if FRAG_DEPTH_FLUSH[code](self, alive_bits) {
                return;
            }
        }
        self.flush_frag_depth_scalar(alive_bits, front, false);
    }

    /// Cold per-pixel fallback for the late-Z paths when the SIMD flush cannot run.
    #[cold]
    #[inline(never)]
    fn flush_frag_depth_scalar(&mut self, alive_bits: u32, front: bool, mrt: bool) {
        let ctx = self.ctx;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (alive_bits >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            macro_rules! lane {
                ($li:expr) => {{
                    let li = $li;
                    if qm & (1 << li) != 0 {
                        let lane = (lane0 + li) & (LANES_PER_BATCH - 1);
                        let px = px0 + (li as i32 & 1);
                        let py = py0 + (li as i32 >> 1);
                        let zs_i = depth_lane(self.batch, ql, li);
                        let w_i = frag_depth_lane(self.batch, ql, li);
                        let z = resolve_frag_depth(w_i, sanitize_depth(zs_i));
                        if self.test_px(px, py, z, front) {
                            if mrt {
                                self.commit_px_mrt(px, py, z, front, lane, ctx.color_outputs);
                            } else {
                                let (cr, cg, cb, ca) = if ctx.writes_color {
                                    batch_out_rgba(self.batch, 0, lane)
                                } else {
                                    (0.0, 0.0, 0.0, 0.0)
                                };
                                self.commit_px_color(
                                    px,
                                    py,
                                    z,
                                    front,
                                    cr,
                                    cg,
                                    cb,
                                    ca,
                                    ctx.color_outputs,
                                );
                            }
                        }
                    }
                }};
            }
            lane!(0usize);
            lane!(1usize);
            lane!(2usize);
            lane!(3usize);
        }
    }

    /// Cached SIMD `gl_FragDepth` flush: one compare and one pack per quad into the tile.
    #[inline(never)]
    fn flush_single_frag_depth_cached(&mut self, alive_bits: u32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let state = ctx.state;
        let lequal = state.depth.func == CompareFunc::Lequal;
        let write_depth = state.depth.write_mask;
        let force = ctx.force_opaque_alpha;
        let full_mask = state.color_mask == [true; 4];
        let keep = color_mask_keep(force_alpha_mask(state.color_mask, force));
        let alpha_or = if force { 0xFF00_0000 } else { 0 };
        let mut rows = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let m = (alive_bits >> (ql * 4)) & 0xF;
            if m == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let base =
                ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
            let at0 = base;
            let at1 = (base + 1) & TILE_MASK;
            let at2 = (base + TILE_STRIDE) & TILE_MASK;
            let at3 = (base + TILE_STRIDE + 1) & TILE_MASK;
            let cur = Lane4::from_f32s(
                cache.depth[at0],
                cache.depth[at1],
                cache.depth[at2],
                cache.depth[at3],
            );
            let zs = sanitize_depth_lane(batch.depth[ql]);
            let written = frag_depth_quad(batch, ql);
            let z = resolve_frag_depth_lane(written, zs);
            let cmp = if lequal { z.le(cur) } else { z.lt(cur) };
            let pass = m & cmp.bitmask();
            if pass == 0 {
                continue;
            }
            let zf = z.to_f32s();
            let ats = [at0, at1, at2, at3];
            if write_depth {
                if pass == 0xF {
                    cache.depth[at0] = zf[0];
                    cache.depth[at1] = zf[1];
                    cache.depth[at2] = zf[2];
                    cache.depth[at3] = zf[3];
                } else {
                    let mut dm = pass;
                    while dm != 0 {
                        let li = dm.trailing_zeros() as usize;
                        dm &= dm - 1;
                        cache.depth[ats[li & 3]] = zf[li & 3];
                    }
                }
            }
            let packed = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            if full_mask {
                if pass == 0xF {
                    cache.color[at0] = packed[0];
                    cache.color[at1] = packed[1];
                    cache.color[at2] = packed[2];
                    cache.color[at3] = packed[3];
                } else {
                    let mut cm = pass;
                    while cm != 0 {
                        let li = cm.trailing_zeros() as usize;
                        cm &= cm - 1;
                        cache.color[ats[li & 3]] = packed[li & 3];
                    }
                }
            } else {
                let mut cm = pass;
                while cm != 0 {
                    let li = cm.trailing_zeros() as usize;
                    cm &= cm - 1;
                    let at = ats[li & 3];
                    let dst = u32::from_le_bytes(cache.color[at]);
                    let src = u32::from_le_bytes(packed[li & 3]);
                    cache.color[at] = ((dst & keep) | (src & !keep)).to_le_bytes();
                }
            }
            rows |= quad_row_mask(py0, tile.y, pass);
        }
        if rows != 0 {
            cache.dirty_color |= rows;
            if write_depth {
                cache.dirty_depth |= rows;
            }
        }
    }

    /// Uncached SIMD `gl_FragDepth` flush directly into a linear RGBA8 target.
    fn flush_single_frag_depth_target(&mut self, alive_bits: u32) -> bool {
        let ctx = self.ctx;
        let state = ctx.state;
        let batch = &*self.batch;
        let target = &mut *self.target;
        if target.width == 0 || target.height == 0 {
            return false;
        }
        let width = target.width as usize;
        let height = target.height as usize;
        let Some(depth_buf) = target.depth.as_mut() else {
            return false;
        };
        let Some(Some(ColorPlane::Rgba8(px))) = target.colors.get_mut(0) else {
            return false;
        };
        if px.srgb {
            return false;
        }
        let lequal = state.depth.func == CompareFunc::Lequal;
        let write_depth = state.depth.write_mask;
        let force = ctx.force_opaque_alpha;
        let full_mask = state.color_mask == [true; 4];
        let keep = color_mask_keep(force_alpha_mask(state.color_mask, force));
        let alpha_or = if force { 0xFF00_0000 } else { 0 };
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let m = (alive_bits >> (ql * 4)) & 0xF;
            if m == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let in_bounds =
                px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
            if m != 0xF || !in_bounds || !full_mask {
                FRAG_DEPTH_GENERAL[usize::from(lequal)](
                    batch,
                    alive_bits,
                    q,
                    depth_buf,
                    &mut px.bytes,
                    width,
                    write_depth,
                    full_mask,
                    keep,
                    alpha_or,
                );
                continue;
            }
            {
                let base = py0 as usize * width + px0 as usize;
                let cur = match (
                    depth_buf
                        .get(base..base + 2)
                        .and_then(|s| <&[f32; 2]>::try_from(s).ok()),
                    depth_buf
                        .get(base + width..base + width + 2)
                        .and_then(|s| <&[f32; 2]>::try_from(s).ok()),
                ) {
                    (Some(d0), Some(d1)) => Lane4::from_f32s(d0[0], d0[1], d1[0], d1[1]),
                    _ => continue,
                };
                let zs = sanitize_depth_lane(batch.depth[ql]);
                let written = frag_depth_quad(batch, ql);
                let z = resolve_frag_depth_lane(written, zs);
                let cmp = if lequal { z.le(cur) } else { z.lt(cur) };
                let pass = cmp.bitmask() & 0xF;
                if pass == 0 {
                    continue;
                }
                if write_depth {
                    let zf = z.to_f32s();
                    if pass == 0xF {
                        store_depth_row2(depth_buf, base, zf[0], zf[1]);
                        store_depth_row2(depth_buf, base + width, zf[2], zf[3]);
                    } else {
                        let mut dm = pass;
                        while dm != 0 {
                            let li = dm.trailing_zeros() as usize;
                            dm &= dm - 1;
                            let idx = base + (li >> 1) * width + (li & 1);
                            depth_buf[idx] = zf[li & 3];
                        }
                    }
                }
                let w = pack_rgba8_quad_or_words(
                    batch.outs[0][0].0[ql],
                    batch.outs[0][1].0[ql],
                    batch.outs[0][2].0[ql],
                    batch.outs[0][3].0[ql],
                    alpha_or,
                );
                if pass == 0xF {
                    let top = (u64::from(w[1]) << 32) | u64::from(w[0]);
                    let bot = (u64::from(w[3]) << 32) | u64::from(w[2]);
                    let base0 = base * 4;
                    if let Some(dst) = px.bytes.get_mut(base0..base0 + 8) {
                        dst.copy_from_slice(&top.to_le_bytes());
                    }
                    let base2 = (base + width) * 4;
                    if let Some(dst) = px.bytes.get_mut(base2..base2 + 8) {
                        dst.copy_from_slice(&bot.to_le_bytes());
                    }
                } else {
                    let mut cm = pass;
                    while cm != 0 {
                        let li = cm.trailing_zeros() as usize;
                        cm &= cm - 1;
                        let idx = base + (li >> 1) * width + (li & 1);
                        let base = idx * 4;
                        if let Some(dst) = px.bytes.get_mut(base..base + 4) {
                            dst.copy_from_slice(&w[li & 3].to_le_bytes());
                        }
                    }
                }
                continue;
            }
        }
        true
    }

    /// MRT sibling of `flush_single_frag_depth`, sharing the shader-driven depth test.
    #[inline(never)]
    fn flush_mrt_frag_depth(&mut self, alive_bits: u32, front: bool) {
        self.flush_frag_depth_scalar(alive_bits, front, true);
    }

    /// Packs point sprites into 2x2 quads so up to 16 pixels share one `vm.run` batch.
    /// Points batch across the draw unless a depth-tested sprite overlaps pending quads.
    #[inline(never)]
    fn draw_points(&mut self, vertices: &[f32], stride: usize, budget: &mut usize) -> bool {
        let ctx = self.ctx;
        let vary_stride = ctx.vary_stride;
        let clip = ctx.clip;
        let point_mask = ctx.builtin_mask
            & ((1 << builtin_id::POINT_COORD_X) | (1 << builtin_id::POINT_COORD_Y));
        let early_test = ctx.has_pixel_test && !ctx.uses_discard;
        let mut truncated = false;
        'points: for v in vertices.chunks_exact(stride) {
            if *budget == 0 {
                truncated = true;
                break;
            }
            let pos_clip = vert_clip(v);
            if !(pos_clip[3] > 0.0
                && pos_clip[2] + pos_clip[3] >= 0.0
                && pos_clip[2] <= pos_clip[3])
            {
                continue;
            }
            let Some((pos, depth, inv_w)) = project_clip(pos_clip, ctx.state, ctx.height) else {
                continue;
            };
            let size = vert_point_size(v);
            if !size.is_finite() {
                continue;
            }
            // Aliased points clamp to the advertised [1, 64] range, never to 0 pixels.
            let size = size.clamp(1.0, MAX_POINT_SIZE);
            let left = pos[0] - size * 0.5;
            let top = pos[1] - size * 0.5;
            let x0 = ((left - 0.5).ceil() as i32)
                .max(clip.x)
                .min(clip.x + clip.w);
            let x1 = ((left + size - 0.5).ceil() as i32)
                .max(clip.x)
                .min(clip.x + clip.w);
            let y0 = ((top - 0.5).ceil() as i32).max(clip.y).min(clip.y + clip.h);
            let y1 = ((top + size - 0.5).ceil() as i32)
                .max(clip.y)
                .min(clip.y + clip.h);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let vary = v
                .get(CLIP_HEADER_FLOATS..CLIP_HEADER_FLOATS + vary_stride)
                .unwrap_or(&[]);
            let z = sanitize_depth(depth);
            // A depth-tested sprite that overlaps a queued quad must test against its writes.
            if early_test
                && self.batch.quads > 0
                && self.point_rect_overlaps_pending(x0, x1, y0, y1)
            {
                self.flush();
            }
            // A point rect needs no even alignment, so quads start at the rect corner.
            let mut qy = y0;
            'rows: while qy < y1 {
                let mut qx = x0;
                while qx < x1 {
                    let cov = if qx + 1 < x1 && qy + 1 < y1 {
                        0xF
                    } else {
                        let mut bits = 0u32;
                        for i in 0..4 {
                            let px = qx + (i & 1);
                            let py = qy + (i >> 1);
                            if px >= x0 && px < x1 && py >= y0 && py < y1 {
                                bits |= 1 << i;
                            }
                        }
                        bits
                    };
                    if cov != 0 {
                        // A discard defers its depth test to the flush, exactly like `shade_one`.
                        let ok = if !ctx.uses_discard && ctx.has_pixel_test {
                            let mut bits = 0u32;
                            let mut m = cov;
                            while m != 0 {
                                let i = m.trailing_zeros() as usize;
                                m &= m - 1;
                                let px = qx + (i as i32 & 1);
                                let py = qy + (i as i32 >> 1);
                                if self.test_px(px, py, z, true) {
                                    bits |= 1 << i;
                                }
                            }
                            bits
                        } else {
                            cov
                        };
                        if ok != 0 {
                            if *budget == 0 {
                                truncated = true;
                                break 'rows;
                            }
                            *budget -= 1;
                            if self.batch.quads == QUADS_PER_BATCH {
                                self.flush();
                            }
                            self.queue_point_quad(
                                qx, qy, cov, ok, z, inv_w, vary, left, top, size, point_mask,
                            );
                            if self.batch.quads == QUADS_PER_BATCH {
                                self.flush();
                            }
                        }
                    }
                    qx += 2;
                }
                qy += 2;
            }
            if truncated {
                break 'points;
            }
        }
        self.flush();
        truncated
    }

    /// True when a point's pixel rect overlaps any queued quad's 2x2 cell.
    #[inline(always)]
    fn point_rect_overlaps_pending(&self, x0: i32, x1: i32, y0: i32, y1: i32) -> bool {
        for i in 0..self.batch.quads {
            let ql = i & QUAD_MASK;
            let px = self.batch.qx[ql];
            let py = self.batch.qy[ql];
            if px < x1 && px + 2 > x0 && py < y1 && py + 2 > y0 {
                return true;
            }
        }
        false
    }

    /// Fills one batch slot with a point's constant varyings, depth, and builtins.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn queue_point_quad(
        &mut self,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        depth: f32,
        inv_w: f32,
        vary: &[f32],
        left: f32,
        top: f32,
        size: f32,
        point_mask: u16,
    ) {
        let ctx = self.ctx;
        let ql = self.batch.quads & QUAD_MASK;
        if self.batch.quads == 0 {
            self.batch.front = true;
        }
        for (slot, value) in self.batch.fs_in.iter_mut().enumerate() {
            value.0[ql] = Lane4::splat_f32(vary.get(slot).copied().unwrap_or(0.0));
        }
        let lane0 = ql * 4;
        self.batch.qx[ql] = qx;
        self.batch.qy[ql] = qy;
        self.batch.depth[ql] = Lane4::splat_f32(depth);
        if ctx.builtin_mask != 0 {
            let h = ctx.height;
            self.batch.inv_w[ql] = Lane4::splat_f32(inv_w);
            self.batch.frag_x[ql] = Lane4::from_f32s(
                qx as f32 + 0.5,
                qx as f32 + 1.5,
                qx as f32 + 0.5,
                qx as f32 + 1.5,
            );
            self.batch.frag_y[ql] = Lane4::from_f32s(
                h - (qy as f32 + 0.5),
                h - (qy as f32 + 0.5),
                h - ((qy + 1) as f32 + 0.5),
                h - ((qy + 1) as f32 + 0.5),
            );
        }
        if point_mask != 0 {
            // Same `(px + 0.5 - left) / size` order as the removed per-pixel loop.
            let pcx = |px: i32| (px as f32 + 0.5 - left) / size;
            let pcy = |py: i32| (py as f32 + 0.5 - top) / size;
            self.batch.pc_x[ql] = Lane4::from_f32s(pcx(qx), pcx(qx + 1), pcx(qx), pcx(qx + 1));
            self.batch.pc_y[ql] = Lane4::from_f32s(pcy(qy), pcy(qy), pcy(qy + 1), pcy(qy + 1));
        }
        self.batch.cov |= cov_bits << lane0;
        self.batch.early_ok |= ok_bits << lane0;
        self.batch.quad_keys[ql] = quad_key(qx, qy);
        self.batch.rows |= quad_row_mask(qy, self.tile.y, ok_bits);
        self.batch.quads += 1;
    }

    #[inline(never)]
    fn draw_lines(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        budget: &mut usize,
    ) -> bool {
        let mut truncated = false;
        match mode {
            PrimitiveMode::Lines => {
                let mut chunks = vertices.chunks_exact(stride);
                while let (Some(a), Some(b)) = (chunks.next(), chunks.next()) {
                    if self.segment(a, b, budget) {
                        truncated = true;
                        break;
                    }
                }
            }
            PrimitiveMode::LineStrip => {
                let mut chunks = vertices.chunks_exact(stride);
                if let Some(mut prev) = chunks.next() {
                    for next in chunks {
                        if self.segment(prev, next, budget) {
                            truncated = true;
                            break;
                        }
                        prev = next;
                    }
                }
            }
            PrimitiveMode::LineLoop => {
                let mut chunks = vertices.chunks_exact(stride);
                if let Some(first) = chunks.next() {
                    let mut prev = first;
                    let mut pairs = 0usize;
                    for next in chunks {
                        pairs += 1;
                        if self.segment(prev, next, budget) {
                            truncated = true;
                            break;
                        }
                        prev = next;
                    }
                    if !truncated && pairs > 0 {
                        truncated = self.segment(prev, first, budget);
                    }
                }
            }
            _ => {}
        }
        // Batched line fragments are queued, so the draw must drain them before returning.
        self.flush();
        #[cfg(test)]
        {
            self.batch.last_line_batched = self.line_batch;
        }
        truncated
    }

    /// Emits one clipped segment, stopping early when the draw's fragment budget runs out.
    fn segment(&mut self, a: &[f32], b: &[f32], budget: &mut usize) -> bool {
        if *budget == 0 {
            return true;
        }
        let ctx = self.ctx;
        let slots = ctx.vary_stride;
        let az = a.get(2).copied().unwrap_or(0.0);
        let aw = a.get(3).copied().unwrap_or(0.0);
        let bz = b.get(2).copied().unwrap_or(0.0);
        let bw = b.get(3).copied().unwrap_or(0.0);
        let mut t_lo = 0.0f32;
        let mut t_hi = 1.0f32;
        if !clip_segment_plane(aw - EYE_CLIP_W, bw - EYE_CLIP_W, &mut t_lo, &mut t_hi) {
            return false;
        }
        if !clip_segment_plane(az + aw, bz + bw, &mut t_lo, &mut t_hi) {
            return false;
        }
        if !clip_segment_plane(aw - az, bw - bz, &mut t_lo, &mut t_hi) {
            return false;
        }
        if t_lo > t_hi {
            return false;
        }
        if t_lo == 0.0 {
            for (dst, &src) in self.batch.line_a.iter_mut().zip(a) {
                *dst = src;
            }
        } else {
            for (dst, (&av, &bv)) in self.batch.line_a.iter_mut().zip(a.iter().zip(b.iter())) {
                *dst = av + (bv - av) * t_lo;
            }
        }
        if t_hi == 1.0 {
            for (dst, &src) in self.batch.line_b.iter_mut().zip(b) {
                *dst = src;
            }
        } else {
            for (dst, (&av, &bv)) in self.batch.line_b.iter_mut().zip(a.iter().zip(b.iter())) {
                *dst = av + (bv - av) * t_hi;
            }
        }
        let (Some((p0, z0, iw0)), Some((p1, z1, iw1))) = (
            project_clipped_vertex(&self.batch.line_a, ctx.state, ctx.height),
            project_clipped_vertex(&self.batch.line_b, ctx.state, ctx.height),
        ) else {
            return false;
        };
        let clip = ctx.clip;
        let Some((q0, q1, t0, t1)) = clip_screen_segment(
            p0,
            p1,
            clip.x as f32,
            clip.y as f32,
            (clip.x + clip.w) as f32,
            (clip.y + clip.h) as f32,
        ) else {
            return false;
        };
        let dx = q1[0] - q0[0];
        let dy = q1[1] - q0[1];
        let major = dx.abs().max(dy.abs());
        let steps = major.ceil().max(1.0) as i32;
        let limit = (clip.w + clip.h).max(1) * 2 + 2;
        let steps = steps.min(limit);
        // `lineWidth = 2` must cover two pixels, not three: odd widths center on the
        // sample pixel, even widths take the extra column to the right.
        let w_px = (ctx.state.line_width.max(1.0).round() as i32).clamp(1, MAX_LINE_WIDTH_PX);
        let lo = -((w_px - 1) / 2);
        let hi = w_px / 2;
        let along_y = dx.abs() < dy.abs();
        for e in self.batch.line_last.iter_mut() {
            *e = (i32::MIN, i32::MIN);
        }
        for i in 0..=steps {
            let t = t0 + (t1 - t0) * (i as f32 / steps as f32);
            let x = p0[0] + (p1[0] - p0[0]) * t;
            let y = p0[1] + (p1[1] - p0[1]) * t;
            let cx = x.floor() as i32;
            let cy = y.floor() as i32;
            let wa = (1.0 - t) * iw0;
            let wb = t * iw1;
            let iw = wa + wb;
            let inv = if iw > 0.0 { 1.0 / iw } else { 0.0 };
            // A clipped endpoint's varyings follow its clipped position, so interpolate
            // the clipped vertices; flat slots still take the original provoking vertex.
            for s in 0..slots {
                let value = if ctx.is_flat(s) {
                    vert_varying(b, s)
                } else {
                    let va = vert_varying(&self.batch.line_a, s);
                    let vb = vert_varying(&self.batch.line_b, s);
                    (wa * va + wb * vb) * inv
                };
                if let Some(dst) = self.batch.line_vary.get_mut(s) {
                    *dst = value;
                }
            }
            let z = z0 + (z1 - z0) * t;
            for off in lo..=hi {
                let (px, py) = if along_y {
                    (cx + off, cy)
                } else {
                    (cx, cy + off)
                };
                let slot = ((off + 4) as usize) & 15;
                if self.batch.line_last[slot] == (px, py) {
                    continue;
                }
                self.batch.line_last[slot] = (px, py);
                if px < clip.x || px >= clip.x + clip.w || py < clip.y || py >= clip.y + clip.h {
                    continue;
                }
                if *budget == 0 {
                    return true;
                }
                *budget -= 1;
                if self.line_batch {
                    self.queue_line_pixel(px, py, z, iw);
                } else {
                    self.shade_one(px, py, z, iw, true, [0.0, 0.0]);
                }
            }
        }
        false
    }

    /// Queues one line fragment into a 2x2 quad slot of the shared 16-lane batch.
    /// A pixel maps to one `(origin, lane)` pair, so a repeated pixel flushes first.
    fn queue_line_pixel(&mut self, px: i32, py: i32, depth: f32, inv_w: f32) {
        let ctx = self.ctx;
        let qx = px & !1;
        let qy = py & !1;
        let lane = ((px & 1) | ((py & 1) << 1)) as usize;
        let mut slot = None;
        for i in 0..self.batch.quads {
            if self.batch.quad_keys.get(i).copied() == Some(quad_key(qx, qy)) {
                let bit = 1u32 << (i * 4 + lane);
                if self.batch.cov & bit != 0 {
                    // Same pixel already queued: drain it so its depth and blend land first.
                    self.flush();
                } else {
                    slot = Some(i);
                }
                break;
            }
        }
        if slot.is_none() && self.batch.quads == QUADS_PER_BATCH {
            self.flush();
        }
        let z = sanitize_depth(depth);
        // Non-discard lines test depth before the shader, exactly like `shade_one`.
        if !ctx.uses_discard && ctx.has_pixel_test && !self.test_px(px, py, z, true) {
            return;
        }
        let ql = match slot {
            Some(i) => i & QUAD_MASK,
            None => {
                let i = self.batch.quads & QUAD_MASK;
                if i == 0 {
                    self.batch.front = true;
                }
                self.batch.qx[i] = qx;
                self.batch.qy[i] = qy;
                self.batch.quad_keys[i] = quad_key(qx, qy);
                self.batch.quads = i + 1;
                i
            }
        };
        let mask = Lane4::mask_from_bools([lane == 0, lane == 1, lane == 2, lane == 3]);
        self.batch.depth[ql] = Lane4::select(mask, Lane4::splat_f32(z), self.batch.depth[ql]);
        if ctx.builtin_mask != 0 {
            let h = ctx.height;
            self.batch.inv_w[ql] =
                Lane4::select(mask, Lane4::splat_f32(inv_w), self.batch.inv_w[ql]);
            self.batch.frag_x[ql] = Lane4::select(
                mask,
                Lane4::splat_f32(px as f32 + 0.5),
                self.batch.frag_x[ql],
            );
            self.batch.frag_y[ql] = Lane4::select(
                mask,
                Lane4::splat_f32(h - (py as f32 + 0.5)),
                self.batch.frag_y[ql],
            );
        }
        for s in 0..ctx.vary_stride {
            let v = self.batch.line_vary.get(s).copied().unwrap_or(0.0);
            if let Some(dst) = self.batch.fs_in.get_mut(s) {
                dst.0[ql] = Lane4::select(mask, Lane4::splat_f32(v), dst.0[ql]);
            }
        }
        let bit = 1u32 << (ql * 4 + lane);
        self.batch.cov |= bit;
        if !ctx.uses_discard {
            self.batch.early_ok |= bit;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn shade_one(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        inv_w: f32,
        front: bool,
        point: [f32; 2],
    ) {
        let ctx = self.ctx;
        let idx = py as usize * self.target.width as usize + px as usize;
        let mut z = sanitize_depth(depth);
        // A `gl_FragDepth` shader can only be tested once it has run.
        let early_test = !ctx.uses_discard && !ctx.frag_depth;
        if early_test && !test_pixel(ctx.state, self.target, idx, z, front) {
            return;
        }
        let mut colors = NO_COLORS;
        if ctx.writes_color {
            if let Some(trivial) = ctx.fast_color {
                let sampled = match trivial {
                    TrivialFragment::Sampled2D {
                        sampler_slot,
                        uv_varying_slot,
                    } => {
                        let s = uv_varying_slot as usize;
                        let u = self.batch.line_vary.get(s).copied().unwrap_or(0.0);
                        let v = self.batch.line_vary.get(s + 1).copied().unwrap_or(0.0);
                        Some(ctx.samplers.sample_2d(
                            sampler_slot,
                            Lane4::splat_f32(u),
                            Lane4::splat_f32(v),
                        ))
                    }
                    _ => None,
                };
                colors[0] = match trivial {
                    TrivialFragment::ConstantColor(bits) => bits.map(f32::from_bits),
                    TrivialFragment::UniformColor { uniform_offset } => {
                        let off = uniform_offset as usize;
                        core::array::from_fn(|c| {
                            ctx.fs_uniforms.get(off + c).copied().unwrap_or(0.0)
                        })
                    }
                    TrivialFragment::VaryingColor { varying_slot } => {
                        let s = varying_slot as usize;
                        core::array::from_fn(|c| {
                            self.batch.line_vary.get(s + c).copied().unwrap_or(0.0)
                        })
                    }
                    TrivialFragment::Sampled2D { .. } => match sampled {
                        Some(s) => core::array::from_fn(|c| s[c].to_f32s()[0]),
                        None => [0.0; 4],
                    },
                };
            } else {
                let stride = ctx.vary_stride;
                for (s, dst) in self.batch.fs_in.iter_mut().enumerate().take(stride) {
                    let v = self.batch.line_vary.get(s).copied().unwrap_or(0.0);
                    *dst = Lane16::splat_f32(v);
                }
                let builtins = FragmentBuiltins {
                    frag_coord_x: Lane16::splat_f32(px as f32 + 0.5),
                    frag_coord_y: Lane16::splat_f32(ctx.height - (py as f32 + 0.5)),
                    frag_coord_z: Lane16::splat_f32(z),
                    frag_coord_w: Lane16::splat_f32(inv_w),
                    front_facing: if front {
                        Lane16::all_ones()
                    } else {
                        Lane16::zero()
                    },
                    point_coord_x: Lane16::splat_f32(point[0]),
                    point_coord_y: Lane16::splat_f32(point[1]),
                };
                if !self.vm_ready {
                    self.vm
                        .init_draw(&ctx.program.fs, ctx.fs_uniforms, ctx.samplers);
                    self.vm_ready = true;
                }
                // One pixel per call has no neighbouring lane, so no coarse derivative scale.
                self.vm.set_deriv_scale(1.0);
                let Batch { fs_in, outs, .. } = &mut *self.batch;
                let alive = self.vm.exec_fragment(
                    &ctx.program.fs,
                    ctx.fs_uniforms,
                    ctx.samplers,
                    &builtins,
                    fs_in.as_slice(),
                    mask16(1),
                    &mut outs[..],
                );
                if ctx.uses_discard && alive_bitmask(1, alive) == 0 {
                    return;
                }
                for (o, color) in colors.iter_mut().enumerate().take(ctx.color_outputs) {
                    *color = core::array::from_fn(|c| self.batch.outs[o][c].to_array()[0]);
                }
                if ctx.frag_depth {
                    let written = frag_depth_quad(&*self.batch, 0).to_f32s()[0];
                    z = resolve_frag_depth(written, z);
                }
            }
        }
        if (ctx.uses_discard || ctx.frag_depth)
            && !test_pixel(ctx.state, self.target, idx, z, front)
        {
            return;
        }
        let count = if ctx.writes_color {
            ctx.color_outputs
        } else {
            0
        };
        write_pixel(ctx.state, self.target, idx, z, front, &colors, count);
    }
}

/// Clips a segment's parameter interval against one half-space `fa + t * (fb - fa) >= 0`.
#[inline(always)]
fn clip_segment_plane(fa: f32, fb: f32, t0: &mut f32, t1: &mut f32) -> bool {
    let a_in = fa >= 0.0;
    let b_in = fb >= 0.0;
    if !a_in && !b_in {
        return false;
    }
    if a_in != b_in {
        let denom = fa - fb;
        if denom != 0.0 {
            let t = fa / denom;
            if a_in {
                if t < *t1 {
                    *t1 = t;
                }
            } else if t > *t0 {
                *t0 = t;
            }
        }
    }
    true
}

/// One Liang-Barsky bound of a screen-space segment.
#[inline(always)]
fn clip_segment_bound(p: f32, q: f32, t0: &mut f32, t1: &mut f32) -> bool {
    if p == 0.0 {
        if q < 0.0 {
            return false;
        }
        return true;
    }
    let r = q / p;
    if p < 0.0 {
        if r > *t1 {
            return false;
        }
        if r > *t0 {
            *t0 = r;
        }
    } else {
        if r < *t0 {
            return false;
        }
        if r < *t1 {
            *t1 = r;
        }
    }
    true
}

/// Liang-Barsky clip of a screen-space segment, returning clipped endpoints and parameters.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn clip_screen_segment(
    p0: [f32; 2],
    p1: [f32; 2],
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) -> Option<([f32; 2], [f32; 2], f32, f32)> {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    if !clip_segment_bound(-dx, p0[0] - x0, &mut t0, &mut t1)
        || !clip_segment_bound(dx, x1 - p0[0], &mut t0, &mut t1)
        || !clip_segment_bound(-dy, p0[1] - y0, &mut t0, &mut t1)
        || !clip_segment_bound(dy, y1 - p0[1], &mut t0, &mut t1)
    {
        return None;
    }
    let a = [p0[0] + dx * t0, p0[1] + dy * t0];
    let b = [p0[0] + dx * t1, p0[1] + dy * t1];
    Some((a, b, t0, t1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::target::{
        BlendEquation, BlendFactor, BlendState, ColorPlane, CompareFunc, DepthState, StencilFace,
        StencilOp, StencilState,
    };
    use crate::texture::{
        BoundSamplers, MipFilterMode, SamplerState, TexDataType, TexFormat, Texture, TextureTarget,
        UnpackParams, WrapMode,
    };

    const VS_BASIC: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const VS_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    fn program(vs: &str, fs: &str) -> CompiledProgram {
        compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links")
    }

    /// `div_255` must equal the scalar `x as f32 / 255.0` on every byte value, which is what
    /// keeps the SIMD alpha flush byte-identical to the scalar `blend_rgba` reference now that
    /// it multiplies by a reciprocal instead of dividing.
    #[test]
    fn div_255_matches_the_scalar_quotient_for_every_byte() {
        for b in 0..=255u8 {
            let x = Lane4::from_f32s(b as f32, b as f32, b as f32, b as f32);
            let want = b as f32 / 255.0;
            let got = div_255(x).to_f32s();
            assert_eq!(got, [want; 4], "byte {b}");
            assert_eq!(div_255_scalar(b as f32), want, "scalar byte {b}");
        }
    }

    /// Finite pack must match `pack_u8` on every lane of the `-1..=2` fast-blend range.
    #[test]
    fn finite_pack_matches_pack_u8_on_bounded_values() {
        let values = [
            -1.0f32,
            -0.5,
            -0.0,
            0.0,
            1.0 / 255.0,
            0.5,
            0.75,
            1.0,
            1.5,
            2.0,
            0.1,
            0.9,
            0.333_333_34,
            1.999_999_9,
        ];
        for &v in &values {
            if v < 0.0 {
                continue;
            }
            let l = Lane4::splat_f32(v);
            let got = pack_rgba8_quad_finite(l, l, l, l);
            assert_eq!(got, [[pack_u8(v); 4]; 4], "v={v}");
        }
        let quads = [
            (0.0f32, 0.25, 0.5, 1.0),
            (1.0, 1.0, 1.0, 1.0),
            (1.5, 2.0, 0.5, 0.1),
        ];
        for (r, g, b, a) in quads {
            let scale = |v: f32| Lane4::from_f32s(v, v * 0.75, v * 0.5, v * 0.25);
            let (lr, lg, lb, la) = (scale(r), scale(g), scale(b), scale(a));
            let got = pack_rgba8_quad_finite(lr, lg, lb, la);
            let (rs, gs, bs, as_) = (lr.to_f32s(), lg.to_f32s(), lb.to_f32s(), la.to_f32s());
            for i in 0..4 {
                let want = [
                    pack_u8(rs[i]),
                    pack_u8(gs[i]),
                    pack_u8(bs[i]),
                    pack_u8(as_[i]),
                ];
                assert_eq!(got[i], want, "quad {:?} lane {i}", (r, g, b, a));
            }
        }
    }

    fn fast_blend_kinds() -> [BlendFastKind; 18] {
        [
            BlendFastKind::SrcAlpha { alpha_one: false },
            BlendFastKind::SrcAlpha { alpha_one: true },
            BlendFastKind::SrcAlphaKeepAlpha,
            BlendFastKind::SrcAlphaAlphaReverse,
            BlendFastKind::Premult,
            BlendFastKind::OneOne,
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::SrcAlpha,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::One,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::Keep,
            },
            BlendFastKind::Multiply,
            BlendFastKind::SubtractOneOne,
            BlendFastKind::ReverseSubtractOneOne,
            BlendFastKind::ConstantAlpha(0.55f32.to_bits()),
            BlendFastKind::SrcColorSubtractAlpha,
            BlendFastKind::ConstantColorReverseAlpha([0.3f32, 0.7, 0.5, 0.4].map(f32::to_bits)),
            BlendFastKind::Screen,
            BlendFastKind::Min,
            BlendFastKind::Max,
        ]
    }

    /// Cached fast blend must equal the float fallback for every kind and edge alpha.
    #[test]
    fn cached_fast_blend_matches_float_reference_across_kinds_and_edge_alphas() {
        let alphas = [0.0f32, 0.5, 1.0, 1.0 / 255.0];
        let colors = [
            [0.8f32, 0.1, 0.2],
            [0.0, 1.0, 0.5],
            [1.0, 1.0, 1.0],
            [0.3, 0.6, 0.9],
        ];
        let dst_sets = [
            [
                [0u8, 0, 0, 0],
                [1, 2, 3, 4],
                [127, 128, 129, 130],
                [255, 254, 253, 252],
            ],
            [
                [13, 38, 64, 255],
                [143, 46, 41, 194],
                [84, 125, 46, 161],
                [80, 188, 141, 156],
            ],
        ];
        for kind in fast_blend_kinds() {
            for alpha in alphas {
                for [r, g, b] in colors {
                    let scale = |v: f32| Lane4::from_f32s(v, v * 0.75, v * 0.5, v * 0.25);
                    let (sr, sg, sb) = (scale(r), scale(g), scale(b));
                    let sa = Lane4::from_f32s(alpha, alpha * 0.75, alpha * 0.5, alpha * 0.25);
                    for dst in dst_sets {
                        let fast = blend_cached_fast_quad(kind, false, sr, sg, sb, sa, dst);
                        let reference = blend_cached_float_quad(kind, sr, sg, sb, sa, dst);
                        let Some(fast) = fast else {
                            assert_eq!(kind, BlendFastKind::SrcAlphaAlphaReverse);
                            continue;
                        };
                        assert_eq!(
                            fast,
                            reference,
                            "{kind:?} alpha={alpha} color={:?}",
                            (r, g, b)
                        );
                        for force in [false, true] {
                            let alpha_or = if force { 0xFF00_0000 } else { 0 };
                            for i in 0..4 {
                                let f = or_packed_px(fast[i], alpha_or);
                                let r = or_packed_px(reference[i], alpha_or);
                                assert_eq!(f, r);
                                if force {
                                    assert_eq!(f[3], 255);
                                }
                            }
                        }
                    }
                }
            }
        }
        let dst = dst_sets[0];
        let one = Lane4::splat_f32(0.5);
        let bad = Lane4::from_f32s(1.5, 0.2, 0.3, 0.5);
        assert!(blend_cached_fast_quad(
            BlendFastKind::SrcAlpha { alpha_one: false },
            false,
            bad,
            one,
            one,
            one,
            dst,
        )
        .is_none());
        let bad_alpha = Lane4::from_f32s(1.3, 0.5, 0.5, 0.5);
        assert!(blend_cached_fast_quad(
            BlendFastKind::SrcAlpha { alpha_one: false },
            false,
            one,
            one,
            one,
            bad_alpha,
            dst,
        )
        .is_none());
    }

    /// Fixed-point `u16x8` blending must stay within one LSB of the float formula across
    /// the fixed-point families and representative source, alpha and destination bytes.
    #[test]
    fn fixed_point_blend_stays_within_one_lsb_of_float_reference() {
        for x in 0..=65025u32 {
            let want = (f64::from(x) / 255.0).round() as u32;
            assert_eq!(fp_div255_scalar(x), want, "x={x}");
        }
        let kinds = [
            (
                BlendFixedKind::SrcAlpha { alpha_one: false },
                BlendFastKind::SrcAlpha { alpha_one: false },
            ),
            (
                BlendFixedKind::SrcAlpha { alpha_one: true },
                BlendFastKind::SrcAlpha { alpha_one: true },
            ),
            (BlendFixedKind::Premult, BlendFastKind::Premult),
            (
                BlendFixedKind::SrcAlphaOne {
                    alpha: SrcAlphaOneAlpha::SrcAlpha,
                },
                BlendFastKind::SrcAlphaOne {
                    alpha: SrcAlphaOneAlpha::SrcAlpha,
                },
            ),
            (
                BlendFixedKind::SrcAlphaOne {
                    alpha: SrcAlphaOneAlpha::One,
                },
                BlendFastKind::SrcAlphaOne {
                    alpha: SrcAlphaOneAlpha::One,
                },
            ),
            (
                BlendFixedKind::SrcAlphaOne {
                    alpha: SrcAlphaOneAlpha::Keep,
                },
                BlendFastKind::SrcAlphaOne {
                    alpha: SrcAlphaOneAlpha::Keep,
                },
            ),
        ];
        let alphas = [0.0f32, 0.5, 1.0, 1.0 / 255.0];
        let colors = [
            [0.8f32, 0.1, 0.2],
            [0.0, 1.0, 0.5],
            [1.0, 1.0, 1.0],
            [0.3, 0.6, 0.9],
        ];
        let dst_sets = [
            [
                [0u8, 0, 0, 0],
                [1, 2, 3, 4],
                [127, 128, 129, 130],
                [255, 254, 253, 252],
            ],
            [
                [13, 38, 64, 255],
                [143, 46, 41, 194],
                [84, 125, 46, 161],
                [80, 188, 141, 156],
            ],
        ];
        for (fixed_kind, fast_kind) in kinds {
            assert_eq!(blend_fixed_kind(fast_kind), Some(fixed_kind));
            for alpha in alphas {
                for [r, g, b] in colors {
                    let scale = |v: f32| Lane4::from_f32s(v, v * 0.75, v * 0.5, v * 0.25);
                    let (sr, sg, sb) = (scale(r), scale(g), scale(b));
                    let sa = Lane4::from_f32s(alpha, alpha * 0.75, alpha * 0.5, alpha * 0.25);
                    let rs = sr.to_f32s();
                    let gs = sg.to_f32s();
                    let bs = sb.to_f32s();
                    let as_ = sa.to_f32s();
                    for dst in dst_sets {
                        let reference = blend_cached_float_quad(fast_kind, sr, sg, sb, sa, dst);
                        for i in 0..4 {
                            let src = [
                                pack_u8(rs[i]),
                                pack_u8(gs[i]),
                                pack_u8(bs[i]),
                                pack_u8(as_[i]),
                            ];
                            let got = blend_fixed_pixel(fixed_kind, src, dst[i]);
                            for c in 0..4 {
                                let diff = got[c].abs_diff(reference[i][c]);
                                assert!(
                                    diff <= 1,
                                    "{fixed_kind:?} alpha={alpha} color={:?} dst={:?} lane {i} ch {c}: {got:?} vs {:?}",
                                    (r, g, b),
                                    dst[i],
                                    reference[i]
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// VRS partial masks must touch only their covered lanes and honor forced alpha.
    #[test]
    fn vrs_fast_blend_respects_partial_masks_and_force_alpha() {
        let make_cache = || {
            let mut cache = TileCache::default();
            cache.color = core::array::from_fn(|i| {
                [
                    (i as u8).wrapping_mul(7),
                    (i as u8).wrapping_mul(13),
                    (i as u8).wrapping_mul(29),
                    (i as u8).wrapping_add(64),
                ]
            });
            cache
        };
        let alphas = [0.0f32, 0.5, 1.0, 1.0 / 255.0];
        let colors = [
            [0.8f32, 0.1, 0.2],
            [0.0, 1.0, 0.5],
            [1.0, 1.0, 1.0],
            [0.3, 0.6, 0.9],
        ];
        let at_sets = [[160usize, 161, 192, 193], [1023, 0, 31, 32]];
        let masks = [0xFu32, 0x5, 0xA, 0x1, 0x8, 0x3, 0xC];
        for kind in fast_blend_kinds() {
            for alpha in alphas {
                for [r, g, b] in colors {
                    for at in at_sets {
                        for force in [false, true] {
                            let alpha_or = if force { 0xFF00_0000 } else { 0 };
                            let base = make_cache();
                            let mut full = make_cache();
                            blend_fast_vrs_quad(
                                &mut full, kind, at[0], at[1], at[2], at[3], alpha_or, r, g, b,
                                alpha, 0xF,
                            );
                            for qm in masks {
                                let mut partial = make_cache();
                                blend_fast_vrs_quad(
                                    &mut partial,
                                    kind,
                                    at[0],
                                    at[1],
                                    at[2],
                                    at[3],
                                    alpha_or,
                                    r,
                                    g,
                                    b,
                                    alpha,
                                    qm,
                                );
                                for i in 0..4 {
                                    let idx = at[i] & TILE_MASK;
                                    let want = if qm & (1 << i) != 0 {
                                        full.color[idx]
                                    } else {
                                        base.color[idx]
                                    };
                                    assert_eq!(
                                        partial.color[idx],
                                        want,
                                        "{kind:?} alpha={alpha} color={:?} at={at:?} \
                                         qm={qm:#x} force={force} lane {i}",
                                        (r, g, b)
                                    );
                                    if force && qm & (1 << i) != 0 {
                                        assert_eq!(partial.color[idx][3], 255);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// `pack_u8x4` must be `pack_u8` on every lane, including NaN and both infinities: the
    /// NaN select is what keeps `trunc_i32_bounded_v128` inside its exact range, and this runs
    /// on the host fallback and on `wasm32-wasip1` with and without `+relaxed-simd`.
    #[test]
    fn pack_u8x4_maps_nan_and_infinities_like_pack_u8() {
        let cases = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -1.0,
            0.0,
            0.5,
            1.0,
            2.0,
            1e30,
            -0.0,
            0.999_999_94,
        ];
        for c in cases {
            assert_eq!(pack_u8x4([c; 4]), [pack_u8(c); 4], "channel {c}");
        }
        assert_eq!(
            pack_u8x4([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5]),
            [0, 255, 0, 128]
        );
        // A quad of NaN keeps the saturating pack's zero bytes, and one of `+inf` its 255s.
        let nan = Lane4::splat_f32(f32::NAN);
        let inf = Lane4::splat_f32(f32::INFINITY);
        assert_eq!(pack_rgba8_quad(nan, nan, nan, nan), [[0; 4]; 4]);
        assert_eq!(pack_rgba8_quad(inf, inf, inf, inf), [[255; 4]; 4]);
        let mixed = Lane4::from_f32s(f32::NEG_INFINITY, 0.0, 1.0, 0.5);
        let want = Lane4::pack_rgba8_quad(mixed, mixed, mixed, mixed);
        assert_eq!(pack_rgba8_quad(mixed, mixed, mixed, mixed), want);
    }

    /// The untiled linear-RGBA8 quad blend must match the scalar `blend_linear_px`
    /// reference bit for bit for every blend family, edge alpha, and forced alpha.
    #[test]
    fn rgba8_target_quad_blend_matches_scalar_reference() {
        fn quad<const KIND: u8>(
            src: [[f32; 4]; 4],
            dst: [[u8; 4]; 4],
            force: bool,
        ) -> [[u8; 4]; 4] {
            let sr = Lane4::from_f32s(src[0][0], src[1][0], src[2][0], src[3][0]);
            let sg = Lane4::from_f32s(src[0][1], src[1][1], src[2][1], src[3][1]);
            let sb = Lane4::from_f32s(src[0][2], src[1][2], src[2][2], src[3][2]);
            let sa = Lane4::from_f32s(src[0][3], src[1][3], src[2][3], src[3][3]);
            let alpha_or = if force { 0xFF00_0000 } else { 0 };
            let words = [
                u32::from_le_bytes(dst[0]),
                u32::from_le_bytes(dst[1]),
                u32::from_le_bytes(dst[2]),
                u32::from_le_bytes(dst[3]),
            ];
            blend_target_quad_kind::<KIND>(sr, sg, sb, sa, words, alpha_or).map(|w| w.to_le_bytes())
        }
        let kinds = [
            (0u8, None),
            (1, Some(LinearBlendKind::SrcAlpha)),
            (2, Some(LinearBlendKind::AlphaOne)),
            (3, Some(LinearBlendKind::KeepAlpha)),
            (4, Some(LinearBlendKind::Premult)),
            (5, Some(LinearBlendKind::OneOne)),
            (6, Some(LinearBlendKind::SrcAlphaOne)),
        ];
        let dst_sets = [
            [
                [0, 0, 0, 0],
                [1, 2, 3, 4],
                [127, 128, 129, 130],
                [255, 254, 253, 252],
            ],
            [
                [13, 38, 64, 255],
                [143, 46, 41, 194],
                [84, 125, 46, 161],
                [80, 188, 141, 156],
            ],
        ];
        let color_sets = [
            [
                [0.0, 0.5, 1.0, 0.0],
                [0.8, 0.1, 0.2, 0.5],
                [1.0, 1.0, 1.0, 1.0],
                [0.3, 0.6, 0.9, 1.0 / 255.0],
            ],
            [
                [0.25, 0.75, 0.125, 0.5],
                [0.9, 0.2, 0.4, 0.25],
                [0.1, 0.9, 0.8, 0.75],
                [0.5, 0.5, 0.5, 0.0],
            ],
            [
                [1.5, -0.2, 0.25, 0.75],
                [f32::NAN, 0.5, 0.5, 0.5],
                [f32::INFINITY, 0.25, 0.5, 0.5],
                [-1.0, 2.0, 0.5, 1.5],
            ],
            [
                [0.2, 0.4, 0.6, 0.8],
                [0.8, 0.6, 0.4, 0.2],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0, 0.5],
            ],
        ];
        for (code, kind) in kinds {
            for force in [false, true] {
                for src in color_sets {
                    for dst in dst_sets {
                        let got = match code {
                            0 => quad::<0>(src, dst, force),
                            1 => quad::<1>(src, dst, force),
                            2 => quad::<2>(src, dst, force),
                            3 => quad::<3>(src, dst, force),
                            4 => quad::<4>(src, dst, force),
                            5 => quad::<5>(src, dst, force),
                            _ => quad::<6>(src, dst, force),
                        };
                        for i in 0..4 {
                            let want = match kind {
                                Some(kind) => {
                                    force_alpha_packed(blend_linear_px(dst[i], src[i], kind), force)
                                }
                                None => force_alpha_packed(pack_u8x4(src[i]), force),
                            };
                            assert_eq!(
                                got[i], want,
                                "code={code} force={force} lane {i} src={:?} dst={:?}",
                                src[i], dst[i]
                            );
                        }
                    }
                }
            }
        }
        for b in 0..=255u8 {
            let dst = [
                [b, b.wrapping_mul(3), b.wrapping_mul(7), b],
                [255 - b, b.wrapping_mul(5), b.wrapping_mul(11), 255 - b],
                [b, 255 - b, b, 255 - b],
                [
                    b.wrapping_mul(13),
                    b.wrapping_mul(17),
                    b.wrapping_mul(19),
                    b,
                ],
            ];
            let src = [[0.8, 0.1, 0.2, 0.5]; 4];
            let got = quad::<1>(src, dst, false);
            for i in 0..4 {
                let want = blend_linear_px(dst[i], src[i], LinearBlendKind::SrcAlpha);
                assert_eq!(got[i], want, "byte {b} lane {i}");
            }
        }
    }

    /// Negative control for the sanitize the bounded trunc depends on: with `+relaxed-simd`
    /// the lane must already be a finite `0..=1` value, because `relaxed_trunc` is
    /// implementation-defined for NaN and out-of-range inputs.
    #[cfg(all(target_arch = "wasm32", target_feature = "relaxed-simd"))]
    #[test]
    fn relaxed_pack_sanitizes_nan_and_infinities_before_the_trunc() {
        let v = Lane4::from_f32s(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5);
        assert_eq!(clamp_u8_lanes(v).to_f32s(), [0.0, 1.0, 0.0, 0.5]);
        let nan = clamp_u8_lanes(Lane4::splat_f32(f32::NAN)).to_f32s();
        assert!(
            nan.iter().all(|x| *x == 0.0),
            "NaN must be 0 before the trunc: {nan:?}"
        );
    }

    fn program2(vs: &str, fs: &str) -> CompiledProgram {
        compile_and_link(vs, fs, GlApi::WebGl2, &[]).expect("program links")
    }

    fn fs_const(c: [f32; 4]) -> String {
        let rgba = format!("vec4({:?}, {:?}, {:?}, {:?})", c[0], c[1], c[2], c[3]);
        format!("precision highp float;\nvoid main() {{ gl_FragColor = {rgba}; }}")
    }

    fn target(w: u32, h: u32) -> RenderTarget {
        RenderTarget::new(w, h, true, true).expect("render target")
    }

    fn state(w: u32, h: u32) -> DrawState {
        DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            ..DrawState::default()
        }
    }

    fn vertex(x: f32, y: f32, z: f32, w: f32) -> ClipVertex {
        ClipVertex {
            clip: [x, y, z, w],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        }
    }

    /// Packs fixed-size test vertices into the compact stride `program`'s varyings need.
    fn compact_verts(verts: &[ClipVertex], program: &CompiledProgram) -> (Vec<f32>, usize) {
        let slots = (program.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let mut flat = Vec::with_capacity(verts.len().saturating_mul(stride));
        for v in verts {
            flat.extend_from_slice(&v.clip);
            flat.push(v.point_size);
            flat.extend_from_slice(&v.varyings[..slots]);
        }
        (flat, stride)
    }

    fn varying(x: f32, y: f32, z: f32, w: f32, slots: &[f32]) -> ClipVertex {
        let mut v = vertex(x, y, z, w);
        v.varyings[..slots.len()].copy_from_slice(slots);
        v
    }

    fn draw(
        mode: PrimitiveMode,
        verts: &[ClipVertex],
        prog: &CompiledProgram,
        st: &DrawState,
        t: &mut RenderTarget,
    ) {
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(mode, verts, prog, &[], &NullSampler, st, t, &mut vm);
    }

    fn pixel(t: &RenderTarget, x: usize, y: usize) -> [u8; 4] {
        let bytes = t.primary_rgba8().expect("rgba8 attachment");
        let base = (y * t.width as usize + x) * 4;
        [
            bytes[base],
            bytes[base + 1],
            bytes[base + 2],
            bytes[base + 3],
        ]
    }

    fn red() -> CompiledProgram {
        program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]))
    }

    #[test]
    fn triangle_covers_expected_pixels_only() {
        let prog = red();
        let mut t = target(8, 8);
        let st = state(8, 8);
        let verts = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(1.0, 1.0, 0.0, 1.0),
        ];
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 6, 6), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 7, 7), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 1, 1), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn shared_diagonal_blends_exactly_once() {
        let prog = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.5]));
        let mut t = target(8, 8);
        let mut st = state(8, 8);
        st.blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let verts = [
            vertex(-1.0, 1.0, 0.0, 1.0),
            vertex(1.0, 1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(-1.0, 1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(-1.0, -1.0, 0.0, 1.0),
        ];
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        for y in 0..8usize {
            for x in 0..8usize {
                assert_eq!(pixel(&t, x, y), [128, 0, 0, 128], "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn near_plane_clip_one_and_two_vertices() {
        let prog = red();
        let mut t = target(16, 16);
        t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
        let st = state(16, 16);
        let one = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(0.0, 1.0, -2.0, 1.0),
        ];
        draw(PrimitiveMode::Triangles, &one, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 8, 12), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 8, 4), [0, 0, 255, 255]);
        assert_eq!(pixel(&t, 1, 9), [0, 0, 255, 255]);
        assert_clean(&t, [255, 0, 0, 255], [0, 0, 255, 255]);

        let mut t = target(16, 16);
        t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
        let two = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, -2.0, 1.0),
            vertex(1.0, 1.0, -2.0, 1.0),
        ];
        draw(PrimitiveMode::Triangles, &two, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 6, 14), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 2, 9), [0, 0, 255, 255]);
        assert_eq!(pixel(&t, 8, 4), [0, 0, 255, 255]);
        assert_clean(&t, [255, 0, 0, 255], [0, 0, 255, 255]);
    }

    /// Three.js `Sky` writes `gl_Position.z = gl_Position.w` on a box around the camera, so
    /// each side face is clipped at `w = 0`. A clipped vertex that rounded down to
    /// `w <= MIN_CLIP_W` dropped the whole `-X` face and left a black band on the left edge.
    #[test]
    fn sky_box_clipped_at_the_eye_plane_covers_every_pixel() {
        let prog = red();
        let mut t = target(64, 8);
        t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
        let st = state(64, 8);
        let h = 5000.0f32;
        // A 64x8 viewport sees 60 degrees across and 24 down: past the cube's 45 degree
        // corner, so the -X and +X faces each own a side band instead of a sliver.
        let (kx, ky) = (0.577f32, 4.62f32);
        let corner = |x: f32, y: f32, z: f32| vertex(kx * x, ky * y, -z, -z);
        let ring = [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
        let mut verts = Vec::new();
        for axis in 0..3 {
            for sign in [-1.0f32, 1.0] {
                let mut quad = [vertex(0.0, 0.0, 0.0, 1.0); 4];
                for (slot, (u, v)) in quad.iter_mut().zip(ring) {
                    let mut p = [0.0f32; 3];
                    p[axis] = sign * h;
                    p[(axis + 1) % 3] = u * h;
                    p[(axis + 2) % 3] = v * h;
                    *slot = corner(p[0], p[1], p[2]);
                }
                verts.extend_from_slice(&quad);
                verts.push(quad[0]);
                verts.push(quad[2]);
            }
        }
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        // The camera sits inside a closed box, so every pixel, the x = 0 edge included, is red.
        for y in 0..8usize {
            for x in 0..64usize {
                assert_eq!(pixel(&t, x, y), [255, 0, 0, 255], "pixel ({x}, {y})");
            }
        }
    }

    /// Every pixel must be exactly one of the two expected colors (no NaN or inversion).
    fn assert_clean(t: &RenderTarget, drawn: [u8; 4], background: [u8; 4]) {
        for y in 0..t.height as usize {
            for x in 0..t.width as usize {
                let p = pixel(t, x, y);
                assert!(p == drawn || p == background, "pixel ({x}, {y}) = {p:?}");
            }
        }
    }

    #[test]
    fn backface_culling_follows_front_face() {
        let prog = red();
        let ccw = [
            vertex(0.0, 0.5, 0.0, 1.0),
            vertex(-0.5, -0.5, 0.0, 1.0),
            vertex(0.5, -0.5, 0.0, 1.0),
        ];
        let cw = [
            vertex(0.5, -0.5, 0.0, 1.0),
            vertex(-0.5, -0.5, 0.0, 1.0),
            vertex(0.0, 0.5, 0.0, 1.0),
        ];

        let mut st = state(8, 8);
        st.cull_mode = CullMode::Back;
        st.front_face = FrontFace::Ccw;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &cw, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 4, 4), [0, 0, 0, 0]);
        draw(PrimitiveMode::Triangles, &ccw, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);

        st.front_face = FrontFace::Cw;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &ccw, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 4, 4), [0, 0, 0, 0]);
        draw(PrimitiveMode::Triangles, &cw, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
    }

    fn depth_state() -> DepthState {
        DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        }
    }

    fn left_half_quad() -> [ClipVertex; 6] {
        [
            vertex(-1.0, 1.0, 0.0, 1.0),
            vertex(0.0, 1.0, 0.0, 1.0),
            vertex(0.0, -1.0, 0.0, 1.0),
            vertex(-1.0, 1.0, 0.0, 1.0),
            vertex(0.0, -1.0, 0.0, 1.0),
            vertex(-1.0, -1.0, 0.0, 1.0),
        ]
    }

    fn fullscreen(z: f32) -> [ClipVertex; 3] {
        [
            vertex(-1.0, -1.0, z, 1.0),
            vertex(3.0, -1.0, z, 1.0),
            vertex(-1.0, 3.0, z, 1.0),
        ]
    }

    #[test]
    fn depth_test_keeps_the_nearer_fragment() {
        let near = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
        let far = program(VS_BASIC, &fs_const([0.0, 1.0, 0.0, 1.0]));
        let mut st = state(8, 8);
        st.depth = depth_state();

        let mut near_verts = left_half_quad();
        for v in &mut near_verts {
            v.clip[2] = -0.5;
        }
        let far_verts = fullscreen(0.0);

        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &near_verts, &near, &st, &mut t);
        draw(PrimitiveMode::Triangles, &far_verts, &far, &st, &mut t);
        assert_eq!(pixel(&t, 1, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 6, 4), [0, 255, 0, 255]);

        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &far_verts, &far, &st, &mut t);
        draw(PrimitiveMode::Triangles, &near_verts, &near, &st, &mut t);
        assert_eq!(pixel(&t, 1, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 6, 4), [0, 255, 0, 255]);
        let depth = t.depth.as_ref().expect("depth buffer");
        assert!((depth[4 * 8 + 1] - 0.25).abs() < 1e-6);
        assert!((depth[4 * 8 + 6] - 0.5).abs() < 1e-6);
    }

    /// WebGL 1 fragment shader writing `gl_FragDepthEXT` to a constant.
    fn fs_frag_depth(depth: f32, color: [f32; 4]) -> String {
        let rgba = format!(
            "vec4({:?}, {:?}, {:?}, {:?})",
            color[0], color[1], color[2], color[3]
        );
        format!(
            "#extension GL_EXT_frag_depth : enable\nprecision highp float;\n\
             void main() {{ gl_FragDepthEXT = {depth:?}; gl_FragColor = {rgba}; }}"
        )
    }

    #[test]
    fn frag_depth_overrides_the_interpolated_z() {
        let near = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
        let mut st = state(8, 8);
        st.depth = depth_state();
        // Clip z 0.0 is window depth 0.5; clip z 0.6 is 0.8.
        let mut t = target(8, 8);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &near,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
        assert!((t.depth.as_ref().unwrap()[4 * 8 + 4] - 0.5).abs() < 1e-6);

        // The far triangle interpolates to 0.8 but writes 0.2, so it wins the LESS test.
        let writing = program(VS_BASIC, &fs_frag_depth(0.2, [0.0, 1.0, 0.0, 1.0]));
        assert!(writing.fs.reflection.writes_frag_depth);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.6),
            &writing,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 4, 4), [0, 255, 0, 255]);
        let depth = t.depth.as_ref().expect("depth buffer");
        assert!(
            (depth[4 * 8 + 4] - 0.2).abs() < 1e-6,
            "wrote {}",
            depth[4 * 8 + 4]
        );
        assert!(
            (depth[4 * 8 + 1] - 0.2).abs() < 1e-6,
            "wrote {}",
            depth[4 * 8 + 1]
        );
    }

    #[test]
    fn frag_depth_failing_less_keeps_color_and_depth() {
        let near = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
        let mut st = state(8, 8);
        st.depth = depth_state();
        let mut t = target(8, 8);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &near,
            &st,
            &mut t,
        );
        // Negative control: 0.9 is behind the stored 0.5, so nothing may change.
        let losing = program(VS_BASIC, &fs_frag_depth(0.9, [0.0, 1.0, 0.0, 1.0]));
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.6),
            &losing,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
        let depth = t.depth.as_ref().expect("depth buffer");
        assert!(
            (depth[4 * 8 + 4] - 0.5).abs() < 1e-6,
            "wrote {}",
            depth[4 * 8 + 4]
        );
    }

    #[test]
    fn frag_depth_clamps_out_of_range_values() {
        let mut st = state(8, 8);
        st.depth = depth_state();
        // A written depth above 1.0 clamps to 1.0 and loses to the cleared buffer.
        let high = program(VS_BASIC, &fs_frag_depth(4.0, [0.0, 1.0, 0.0, 1.0]));
        let mut t = target(8, 8);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &high,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 4, 4), [0, 0, 0, 0]);
        assert_eq!(t.depth.as_ref().unwrap()[4 * 8 + 4], 1.0);
        // A negative depth clamps to 0.0 and writes.
        let low = program(VS_BASIC, &fs_frag_depth(-2.0, [0.0, 1.0, 0.0, 1.0]));
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &low,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 4, 4), [0, 255, 0, 255]);
        assert_eq!(t.depth.as_ref().unwrap()[4 * 8 + 4], 0.0);
    }

    #[test]
    fn frag_depth_is_per_lane_across_one_batch() {
        // The written depth varies with the fragment's x, so lanes must not share a value.
        let fs = r#"
#extension GL_EXT_frag_depth : enable
precision highp float;
void main() {
    gl_FragDepthEXT = gl_FragCoord.x < 4.5 ? 0.1 : 0.9;
    gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
        let prog = program(VS_BASIC, fs);
        assert!(prog.fs.reflection.writes_frag_depth);
        let mut st = state(8, 8);
        st.depth = depth_state();
        let mut t = target(8, 8);
        t.clear_depth(0.5, true, None);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &st,
            &mut t,
        );
        let depth = t.depth.as_ref().expect("depth buffer");
        for x in 0..8usize {
            let expected_depth = if x < 4 { 0.1 } else { 0.5 };
            assert!(
                (depth[4 * 8 + x] - expected_depth).abs() < 1e-6,
                "column {x} wrote {}",
                depth[4 * 8 + x]
            );
            let expected = if x < 4 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 0, 0]
            };
            assert_eq!(pixel(&t, x, 4), expected, "column {x}");
        }
    }

    #[test]
    fn srgb_target_encodes_while_a_linear_target_packs() {
        let prog = program(VS_BASIC, &fs_const([0.21586, 0.21586, 0.21586, 1.0]));
        let st = state(4, 4);
        let mut linear = RenderTarget::new(4, 4, false, false).expect("target");
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &st,
            &mut linear,
        );
        assert_eq!(pixel(&linear, 1, 1), [55, 55, 55, 255]);
        let mut srgb = RenderTarget::with_colors(4, 4, &[ColorFormat::Srgb8Alpha8], false, false)
            .expect("target");
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &st,
            &mut srgb,
        );
        assert_eq!(pixel(&srgb, 1, 1), [128, 128, 128, 255]);
    }

    fn replace_stencil() -> StencilState {
        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 1,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        StencilState {
            enabled: true,
            front: face,
            back: face,
        }
    }

    fn equal_stencil() -> StencilState {
        let face = StencilFace {
            func: CompareFunc::Equal,
            ref_val: 1,
            ..StencilFace::default()
        };
        StencilState {
            enabled: true,
            front: face,
            back: face,
        }
    }

    #[test]
    fn stencil_only_pass_then_stencil_tested_draw() {
        let red = red();
        let green = program(VS_BASIC, &fs_const([0.0, 1.0, 0.0, 1.0]));
        let mut st = state(8, 8);
        st.stencil = replace_stencil();
        st.color_mask = [false; 4];
        let mut t = target(8, 8);
        draw(
            PrimitiveMode::Triangles,
            &left_half_quad(),
            &red,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 1, 4), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0]);
        let stencil = t.stencil.as_ref().expect("stencil buffer");
        assert_eq!(stencil[4 * 8 + 1], 1);
        assert_eq!(stencil[4 * 8 + 6], 0);

        st.color_mask = [true; 4];
        st.stencil = equal_stencil();
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &green,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 1, 4), [0, 255, 0, 255]);
        assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0]);
    }

    #[test]
    fn discard_skips_color_and_depth() {
        let fs = r#"
precision highp float;
void main() {
    if (gl_FragCoord.x < 4.5) discard;
    gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
        let prog = program(VS_BASIC, fs);
        assert!(prog.fs.reflection.uses_discard);
        let mut st = state(8, 8);
        st.depth = depth_state();
        let mut t = target(8, 8);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 1, 4), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 6, 4), [255, 0, 0, 255]);
        let depth = t.depth.as_ref().expect("depth buffer");
        assert_eq!(depth[4 * 8 + 1], 1.0);
        assert!((depth[4 * 8 + 6] - 0.5).abs() < 1e-6);
    }

    const VS_P: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in float a_p;
out float v_p;
void main() { v_p = a_p; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_P: &str = r#"#version 300 es
precision highp float;
in float v_p;
out vec4 fragColor;
void main() { fragColor = vec4(v_p, 0.0, 0.0, 1.0); }
"#;

    const FS_P_FLAT: &str = r#"#version 300 es
precision highp float;
flat in float v_p;
out vec4 fragColor;
void main() { fragColor = vec4(v_p, 0.0, 0.0, 1.0); }
"#;

    #[test]
    fn perspective_correct_and_flat_varyings() {
        let smooth = program2(VS_P, FS_P);
        let flat = program2(VS_P, FS_P_FLAT);
        assert_eq!(smooth.total_varying_slots, 1);
        assert_eq!(smooth.flat_varying_mask, 0);
        assert_eq!(flat.flat_varying_mask & 1, 1);

        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &[1.0]),
            varying(3.0, -3.0, 0.0, 3.0, &[0.0]),
            varying(-3.0, 3.0, 0.0, 3.0, &[0.0]),
        ];
        let st = state(8, 8);
        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &verts, &smooth, &st, &mut t);
        // Barycentrics at (2.5, 3.5): 0.125 / 0.5625 / 0.3125 with 1/w = 1, 1/3, 1/3.
        let expect = (0.125f32 / (0.125 + 0.875 / 3.0) * 255.0).round() as i32;
        let actual = pixel(&t, 2, 3);
        assert!(
            (actual[0] as i32 - expect).abs() <= 1,
            "smooth = {actual:?}, expected {expect}"
        );
        assert_eq!(actual[3], 255);

        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &verts, &flat, &st, &mut t);
        // Provoking vertex is the third, whose v_p is 0.
        assert_eq!(pixel(&t, 2, 3), [0, 0, 0, 255]);
        assert_eq!(pixel(&t, 7, 7), [0, 0, 0, 0]);
    }

    #[test]
    fn points_use_point_size_and_point_coord() {
        let fs = r#"
precision highp float;
void main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }
"#;
        let prog = program(VS_BASIC, fs);
        let st = state(8, 8);
        let mut t = target(8, 8);
        let mut p = vertex(0.0, 0.0, 0.0, 1.0);
        p.point_size = 4.0;
        draw(PrimitiveMode::Points, &[p], &prog, &st, &mut t);
        let corner = pixel(&t, 2, 2);
        assert_eq!(corner[0], 32);
        assert_eq!(corner[1], 32);
        let far = pixel(&t, 5, 5);
        assert_eq!(far[0], 223);
        assert_eq!(far[1], 223);
        assert_eq!(pixel(&t, 1, 1), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 6, 6), [0, 0, 0, 0]);
    }

    /// `gl_PointSize` clamps to the advertised aliased range `[1, 64]`, so a huge size
    /// cannot index past the viewport and a zero size still covers one pixel.
    #[test]
    fn point_size_clamps_to_the_aliased_range() {
        let prog = red();
        let st = state(128, 128);
        let drawn = [255, 0, 0, 255];
        let clear = [0, 0, 0, 0];
        let point = |size: f32| {
            let mut p = vertex(0.0, 0.0, 0.0, 1.0);
            p.point_size = size;
            p
        };

        // A huge size clamps to 64 px: a 64x64 box centered at (64, 64), not the target.
        let mut t = target(128, 128);
        draw(PrimitiveMode::Points, &[point(1e6)], &prog, &st, &mut t);
        assert_eq!(pixel(&t, 64, 64), drawn);
        assert_eq!(pixel(&t, 32, 32), drawn);
        assert_eq!(pixel(&t, 95, 95), drawn);
        assert_eq!(
            pixel(&t, 31, 31),
            clear,
            "clamped point escaped its 64 px box"
        );
        assert_eq!(pixel(&t, 96, 96), clear);
        assert_eq!(pixel(&t, 0, 0), clear);

        // Sizes at or below zero clamp up to the one-pixel minimum.
        for size in [0.0, -3.0] {
            let mut t = target(128, 128);
            draw(PrimitiveMode::Points, &[point(size)], &prog, &st, &mut t);
            assert_eq!(
                pixel(&t, 63, 63),
                drawn,
                "size {size} must clamp to one pixel"
            );
            assert_eq!(pixel(&t, 64, 64), clear, "size {size} must not grow");
        }

        // Negative control: a size inside the range keeps its exact 2x2 extent.
        let mut t = target(128, 128);
        draw(PrimitiveMode::Points, &[point(2.0)], &prog, &st, &mut t);
        for y in 63..=64usize {
            for x in 63..=64usize {
                assert_eq!(pixel(&t, x, y), drawn, "2px point at ({x}, {y})");
            }
        }
        assert_eq!(pixel(&t, 62, 62), clear);
        assert_eq!(pixel(&t, 65, 65), clear);
    }

    /// Points past `z = w` are clipped like triangles and lines, not splatted at depth 1.0.
    #[test]
    fn far_plane_clips_points() {
        let prog = red();
        let st = state(8, 8);
        let drawn = [255, 0, 0, 255];
        let clear = [0, 0, 0, 0];
        let point = |z: f32| {
            let mut p = vertex(0.0, 0.0, z, 1.0);
            p.point_size = 4.0;
            p
        };
        let mut t = target(8, 8);
        draw(PrimitiveMode::Points, &[point(0.5)], &prog, &st, &mut t);
        assert_eq!(pixel(&t, 3, 3), drawn, "in-frustum point draws");
        let mut t = target(8, 8);
        draw(PrimitiveMode::Points, &[point(2.0)], &prog, &st, &mut t);
        for y in 0..8usize {
            for x in 0..8usize {
                assert_eq!(
                    pixel(&t, x, y),
                    clear,
                    "pixel ({x}, {y}) past the far plane"
                );
            }
        }
    }

    /// Fragment patterns the batched point path is checked against, mirrored exactly by the
    /// per-pixel reference below.
    #[derive(Clone, Copy)]
    enum PointShader {
        Coord,
        Const([f32; 4]),
        CircleDiscard,
    }

    impl PointShader {
        fn color(self, pc: [f32; 2]) -> [f32; 4] {
            match self {
                PointShader::Coord => [pc[0], pc[1], 0.0, 1.0],
                PointShader::Const(c) => c,
                PointShader::CircleDiscard => [pc[0], pc[1], 0.5, 1.0],
            }
        }

        fn discards(self, pc: [f32; 2]) -> bool {
            match self {
                PointShader::CircleDiscard => {
                    let dx = pc[0] - 0.5;
                    let dy = pc[1] - 0.5;
                    (dx * dx + dy * dy).sqrt() > 0.5
                }
                _ => false,
            }
        }

        fn uses_discard(self) -> bool {
            matches!(self, PointShader::CircleDiscard)
        }
    }

    /// The removed per-pixel loop: one `test_pixel`/`write_pixel` per point pixel.
    fn reference_points(
        verts: &[ClipVertex],
        st: &DrawState,
        t: &mut RenderTarget,
        shader: PointShader,
    ) {
        let Some(clip) = clip_rect(st, t) else { return };
        let count = effective_color_outputs(1, st, t);
        for v in verts {
            if !(v.clip[3] > 0.0 && v.clip[2] + v.clip[3] >= 0.0 && v.clip[2] <= v.clip[3]) {
                continue;
            }
            let Some((pos, depth, _inv_w)) = project_clip(v.clip, st, t.height as f32) else {
                continue;
            };
            let size = v.point_size;
            if !size.is_finite() {
                continue;
            }
            let size = size.clamp(1.0, MAX_POINT_SIZE);
            let left = pos[0] - size * 0.5;
            let top = pos[1] - size * 0.5;
            let x0 = ((left - 0.5).ceil() as i32).clamp(clip.x, clip.x + clip.w);
            let x1 = ((left + size - 0.5).ceil() as i32).clamp(clip.x, clip.x + clip.w);
            let y0 = ((top - 0.5).ceil() as i32).clamp(clip.y, clip.y + clip.h);
            let y1 = ((top + size - 0.5).ceil() as i32).clamp(clip.y, clip.y + clip.h);
            let z = sanitize_depth(depth);
            let discard = shader.uses_discard();
            for py in y0..y1 {
                for px in x0..x1 {
                    let pc = [
                        (px as f32 + 0.5 - left) / size,
                        (py as f32 + 0.5 - top) / size,
                    ];
                    let idx = py as usize * t.width as usize + px as usize;
                    if !discard && !test_pixel(st, t, idx, z, true) {
                        continue;
                    }
                    if discard && shader.discards(pc) {
                        continue;
                    }
                    if discard && !test_pixel(st, t, idx, z, true) {
                        continue;
                    }
                    let mut colors = NO_COLORS;
                    colors[0] = shader.color(pc);
                    write_pixel(st, t, idx, z, true, &colors, count);
                }
            }
        }
    }

    fn assert_same_target(actual: &RenderTarget, expected: &RenderTarget, label: &str) {
        assert_eq!(
            actual.primary_rgba8(),
            expected.primary_rgba8(),
            "{label}: color"
        );
        assert_eq!(actual.depth, expected.depth, "{label}: depth");
        assert_eq!(actual.stencil, expected.stencil, "{label}: stencil");
    }

    /// 4-quad point batching must stay bit-identical to the per-pixel loop for every size,
    /// partial clip, circular discard, alpha blend, forced alpha, and depth test.
    #[test]
    fn batched_points_match_per_pixel_reference() {
        let coord = program(
            VS_BASIC,
            r#"precision highp float;
void main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }"#,
        );
        let circle = program(
            VS_BASIC,
            r#"precision highp float;
void main() {
  vec2 p = gl_PointCoord - vec2(0.5, 0.5);
  if (length(p) > 0.5) discard;
  gl_FragColor = vec4(gl_PointCoord, 0.5, 1.0);
}"#,
        );
        let solid = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.5]));

        for size in [1.0f32, 2.0, 3.5, 7.0, 16.0, 33.0] {
            let mut p = vertex(0.0, 0.0, 0.0, 1.0);
            p.point_size = size;
            let st = state(32, 32);
            let mut actual = target(32, 32);
            let mut expected = target(32, 32);
            draw(PrimitiveMode::Points, &[p], &coord, &st, &mut actual);
            reference_points(&[p], &st, &mut expected, PointShader::Coord);
            assert_same_target(&actual, &expected, &format!("coord size {size}"));
        }

        // Constant vertex varyings must be splatted into every lane of every quad.
        let vary_prog = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\n\
             void main() { gl_FragColor = v_color; }",
        );
        let mut vp = varying(0.0, 0.0, 0.0, 1.0, &[0.25, 0.5, 0.75, 1.0]);
        vp.point_size = 6.0;
        let st = state(32, 32);
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        draw(PrimitiveMode::Points, &[vp], &vary_prog, &st, &mut actual);
        reference_points(
            &[vp],
            &st,
            &mut expected,
            PointShader::Const([0.25, 0.5, 0.75, 1.0]),
        );
        assert_same_target(&actual, &expected, "constant varyings");

        // Odd positions exercise partial edge quads; two points check the per-point flush.
        let mut a = vertex(-0.55, 0.35, 0.0, 1.0);
        a.point_size = 5.5;
        let mut b = vertex(0.4, -0.2, 0.0, 1.0);
        b.point_size = 2.0;
        let st = state(32, 32);
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        draw(PrimitiveMode::Points, &[a, b], &coord, &st, &mut actual);
        reference_points(&[a, b], &st, &mut expected, PointShader::Coord);
        assert_same_target(&actual, &expected, "odd positions");

        // Partial clip at the viewport corner.
        let mut clipped = vertex(-1.0, 1.0, 0.0, 1.0);
        clipped.point_size = 16.0;
        let st = state(32, 32);
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        draw(PrimitiveMode::Points, &[clipped], &coord, &st, &mut actual);
        reference_points(&[clipped], &st, &mut expected, PointShader::Coord);
        assert_same_target(&actual, &expected, "partial clip");

        // Circular discard leaves every corner pixel untouched.
        let mut disc = vertex(0.0, 0.0, 0.0, 1.0);
        disc.point_size = 16.0;
        let st = state(32, 32);
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        draw(PrimitiveMode::Points, &[disc], &circle, &st, &mut actual);
        reference_points(&[disc], &st, &mut expected, PointShader::CircleDiscard);
        assert_same_target(&actual, &expected, "circular discard");
        assert_eq!(pixel(&actual, 8, 8), [0, 0, 0, 0], "discarded corner");
        assert_ne!(pixel(&actual, 16, 16), [0, 0, 0, 0], "kept center");

        // Alpha blend over a cleared destination.
        let mut blend_point = vertex(0.0, 0.0, 0.0, 1.0);
        blend_point.point_size = 7.0;
        let mut st = state(32, 32);
        st.blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        actual.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
        expected.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
        draw(
            PrimitiveMode::Points,
            &[blend_point],
            &solid,
            &st,
            &mut actual,
        );
        reference_points(
            &[blend_point],
            &st,
            &mut expected,
            PointShader::Const([1.0, 0.0, 0.0, 0.5]),
        );
        assert_same_target(&actual, &expected, "alpha blend");

        // Forced opaque alpha with a depth test that both paths run identically.
        let mut forced = vertex(0.0, 0.0, -0.5, 1.0);
        forced.point_size = 9.0;
        let mut st = state(32, 32);
        st.force_opaque_alpha = true;
        st.depth.test_enabled = true;
        let forced_prog = program(VS_BASIC, &fs_const([0.0, 1.0, 0.0, 0.0]));
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        actual.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
        expected.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
        actual.clear_depth(0.5, true, None);
        expected.clear_depth(0.5, true, None);
        // The reference writes the plane directly, so it must not stay deferred.
        expected.materialize_depth();
        draw(
            PrimitiveMode::Points,
            &[forced],
            &forced_prog,
            &st,
            &mut actual,
        );
        reference_points(
            &[forced],
            &st,
            &mut expected,
            PointShader::Const([0.0, 1.0, 0.0, 0.0]),
        );
        assert_same_target(&actual, &expected, "forced alpha with depth");
    }

    /// The untiled linear-RGBA8 point flush (discarded alpha-blended sprites and opaque
    /// sprites, partial edge quads, forced alpha) matches the generic per-pixel path.
    #[test]
    fn rgba8_target_point_flush_matches_generic_path() {
        const FS_DISCARD: &str = r#"precision highp float;
varying vec4 v_color;
void main() {
    vec2 p = gl_PointCoord - vec2(0.5, 0.5);
    float r = length(p);
    if (r > 0.47) discard;
    float a = (1.0 - r * 2.0) * 0.85;
    gl_FragColor = vec4(v_color.rgb * (0.6 + 0.4 * (1.0 - r * 2.0)), a);
}"#;
        let disc_prog = program(VS_VARY, FS_DISCARD);
        let opaque_prog = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\n\
             void main() { gl_FragColor = v_color; }",
        );
        let (w, h) = (37u32, 29u32);
        let mut verts = Vec::new();
        for (i, (x, y, size)) in [
            (-0.9f32, 0.85f32, 9.0f32),
            (0.0, 0.0, 13.5),
            (0.55, -0.35, 7.0),
            (-0.1, 0.4, 5.5),
            (0.95, -0.9, 11.0),
        ]
        .iter()
        .enumerate()
        {
            let c = [(i as f32 * 0.2).fract(), 0.45, 0.85, 0.4 + i as f32 * 0.1];
            let mut v = varying(*x, *y, 0.0, 1.0, &c);
            v.point_size = *size;
            verts.push(v);
        }
        let cases: [(&str, &CompiledProgram, Option<BlendState>, bool); 6] = [
            (
                "discard src-alpha",
                &disc_prog,
                Some(src_alpha_blend(false)),
                false,
            ),
            (
                "discard src-alpha force",
                &disc_prog,
                Some(src_alpha_blend(false)),
                true,
            ),
            ("discard premult", &disc_prog, Some(premult_blend()), false),
            ("discard add", &disc_prog, Some(one_one_blend()), false),
            ("opaque", &opaque_prog, None, false),
            ("opaque force", &opaque_prog, None, true),
        ];
        for (label, prog, blend, force) in cases {
            let mut st = state(w, h);
            if let Some(blend) = blend {
                st.blend = blend;
            }
            st.force_opaque_alpha = force;
            let setup = |t: &mut RenderTarget| {
                t.clear_color([0.2, 0.55, 0.9, 0.7], [true; 4], None);
            };
            let mut fast = target(w, h);
            setup(&mut fast);
            let mut generic = target(w, h);
            setup(&mut generic);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Points,
                &verts,
                prog,
                &[],
                &NullSampler,
                &st,
                &mut fast,
                &mut vm,
            );
            assert!(
                raster.rgba8_target_flushes > 0,
                "{label}: fast flush must run"
            );
            let mut raster = Rasterizer::new();
            let generic_st = generic_state(st);
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Points,
                &verts,
                prog,
                &[],
                &NullSampler,
                &generic_st,
                &mut generic,
                &mut vm,
            );
            assert_eq!(
                raster.rgba8_target_flushes, 0,
                "{label}: generic path must not flush"
            );
            assert_identical(&fast, &generic);
        }
    }

    /// Many small points share one batch, while overlapping depth-tested sprites flush first
    /// so their depth tests still see the earlier sprite's writes.
    #[test]
    fn points_batch_across_sprites_and_flush_on_overlap() {
        let coord = program(
            VS_BASIC,
            r#"precision highp float;
void main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }"#,
        );
        let mut sprites = Vec::new();
        for i in 0..12 {
            let x = -0.8 + (i % 4) as f32 * 0.4;
            let y = -0.6 + (i / 4) as f32 * 0.4;
            let mut p = vertex(x, y, 0.0, 1.0);
            p.point_size = 2.0;
            sprites.push(p);
        }
        let st = state(32, 32);
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        draw(PrimitiveMode::Points, &sprites, &coord, &st, &mut actual);
        reference_points(&sprites, &st, &mut expected, PointShader::Coord);
        assert_same_target(&actual, &expected, "many small sprites");

        let mut near = vertex(-0.2, 0.1, -0.3, 1.0);
        near.point_size = 7.0;
        let mut far = vertex(-0.2, 0.1, 0.3, 1.0);
        far.point_size = 7.0;
        let mut st = state(32, 32);
        st.depth = depth_state();
        for order in [[near, far], [far, near]] {
            let mut actual = target(32, 32);
            let mut expected = target(32, 32);
            expected.materialize_depth();
            draw(PrimitiveMode::Points, &order, &coord, &st, &mut actual);
            reference_points(&order, &st, &mut expected, PointShader::Coord);
            assert_same_target(&actual, &expected, "overlapping depth-tested sprites");
        }
    }

    #[test]
    fn effective_color_outputs_clamps_to_attached_planes() {
        let mut t = target(4, 4);
        let mut st = state(4, 4);
        assert_eq!(effective_color_outputs(4, &st, &t), 1);
        t.colors[1] = Some(crate::target::ColorPlane::new_rgba8(4, 4));
        assert_eq!(effective_color_outputs(4, &st, &t), 1);
        st.draw_buffers[1] = Some(1);
        assert_eq!(effective_color_outputs(4, &st, &t), 2);
        assert_eq!(effective_color_outputs(1, &st, &t), 1);
        st.draw_buffers[1] = Some(3);
        assert_eq!(effective_color_outputs(4, &st, &t), 1);
        st.draw_buffers[1] = Some(1);
        st.draw_buffers[0] = None;
        assert_eq!(effective_color_outputs(4, &st, &t), 2);
        assert_eq!(effective_color_outputs(0, &st, &t), 0);
    }

    /// A two-output shader must still write both attached planes through `flush_mrt`.
    #[test]
    fn mrt_draw_writes_every_attached_plane() {
        const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = "#version 300 es\nprecision highp float;\nout vec4 a;\nout vec4 b;\n\
             void main() { a = vec4(1.0, 0.0, 0.0, 1.0); b = vec4(0.0, 1.0, 0.5, 1.0); }";
        let prog = program2(VS2, fs);
        let verts = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(1.0, 1.0, 0.0, 1.0),
        ];
        let mut t = target(8, 8);
        t.colors[1] = Some(crate::target::ColorPlane::new_rgba8(8, 8));
        let mut st = state(8, 8);
        st.draw_buffers = [Some(0), Some(1), None, None];
        assert_eq!(effective_color_outputs(2, &st, &t), 2);
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 6, 6), [255, 0, 0, 255], "plane 0");
        let bytes = match t.colors[1].as_ref().expect("second plane") {
            crate::target::ColorPlane::Rgba8(v) => v.clone(),
            _ => panic!("expected an RGBA8 plane"),
        };
        let base = (6 * 8 + 6) * 4;
        assert_eq!(&bytes[base..base + 4], &[0, 255, 128, 255], "plane 1");

        // The same shader on a single-attachment target keeps output 1 discarded.
        let mut single = target(8, 8);
        let st = state(8, 8);
        assert_eq!(effective_color_outputs(2, &st, &single), 1);
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut single);
        assert_eq!(pixel(&single, 6, 6), [255, 0, 0, 255]);

        // A four-output shader is clamped the same way, so output 0 still lands.
        let fs4 = "#version 300 es\nprecision highp float;\nout vec4 a;\nout vec4 b;\n\
             out vec4 c;\nout vec4 d;\nvoid main() { a = vec4(1.0, 0.0, 0.0, 1.0);\n\
             b = vec4(0.0); c = vec4(0.0); d = vec4(0.0); }";
        let prog4 = program2(VS2, fs4);
        let mut four = target(8, 8);
        assert_eq!(effective_color_outputs(4, &st, &four), 1);
        draw(PrimitiveMode::Triangles, &verts, &prog4, &st, &mut four);
        assert_eq!(pixel(&four, 6, 6), [255, 0, 0, 255]);
    }

    /// Opaque depth-tested MRT draws on float planes use the target-depth early-Z walk and
    /// the batched float flush: near pixels reject far ones, and partial quads write exactly
    /// the covered lanes.
    #[test]
    fn mrt_float_opaque_zless_and_batched_flush_match_depth() {
        const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let make_fs = |a: [f32; 4], b: [f32; 4], c: [f32; 4]| {
            format!(
                "#version 300 es\nprecision highp float;\nout vec4 a;\nout vec4 b;\nout vec4 c;\n\
                 void main() {{ a = vec4({:?}, {:?}, {:?}, {:?}); \
                 b = vec4({:?}, {:?}, {:?}, {:?}); c = vec4({:?}, {:?}, {:?}, {:?}); }}",
                a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3]
            )
        };
        let near_prog = program2(
            VS2,
            &make_fs(
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [0.25, 0.5, 0.75, 1.0],
            ),
        );
        let far_prog = program2(
            VS2,
            &make_fs(
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 1.0, 0.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            ),
        );
        let part_prog = program2(
            VS2,
            &make_fs(
                [0.5, 0.5, 0.5, 1.0],
                [0.25, 0.25, 0.25, 1.0],
                [0.0, 0.0, 0.0, 1.0],
            ),
        );
        let mut t = target(16, 16);
        t.colors[0] = Some(ColorPlane::new_rgba32f(16, 16));
        t.colors[1] = Some(ColorPlane::new_rgba32f(16, 16));
        t.colors[2] = Some(ColorPlane::new_rgba32f(16, 16));
        let mut st = state(16, 16);
        st.depth = depth_state();
        st.draw_buffers = [Some(0), Some(1), Some(2), None];
        let mut near = fullscreen(-0.5);
        for v in &mut near {
            v.clip[2] = -0.5;
        }
        let far = fullscreen(0.0);
        draw(PrimitiveMode::Triangles, &near, &near_prog, &st, &mut t);
        let floats = |t: &RenderTarget, plane: usize| -> Vec<f32> {
            match t.colors[plane].as_ref().expect("plane") {
                ColorPlane::Rgba32F(v) => v.clone(),
                _ => panic!("expected Rgba32F"),
            }
        };
        let check_px = |t: &RenderTarget, x: usize, y: usize, want: [[f32; 4]; 3]| {
            let base = (y * 16 + x) * 4;
            for (plane, expect) in want.iter().enumerate() {
                let v = floats(t, plane);
                assert_eq!(&v[base..base + 4], expect, "plane {plane} pixel ({x},{y})");
            }
        };
        let near_px = [
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.25, 0.5, 0.75, 1.0],
        ];
        check_px(&t, 8, 8, near_px);
        assert!((t.depth.as_ref().expect("depth")[8 * 16 + 8] - 0.25).abs() < 1e-6);
        // The far draw is fully occluded by the near draw's stored depth.
        draw(PrimitiveMode::Triangles, &far, &far_prog, &st, &mut t);
        check_px(&t, 8, 8, near_px);
        assert!((t.depth.as_ref().expect("depth")[8 * 16 + 8] - 0.25).abs() < 1e-6);
        // A clipped triangle writes its partial edge quads without touching the far side.
        let part = [
            vertex(-1.0, -1.0, -0.75, 1.0),
            vertex(0.0, -1.0, -0.75, 1.0),
            vertex(-1.0, 0.0, -0.75, 1.0),
        ];
        draw(PrimitiveMode::Triangles, &part, &part_prog, &st, &mut t);
        let part_px = [
            [0.5, 0.5, 0.5, 1.0],
            [0.25, 0.25, 0.25, 1.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        check_px(&t, 2, 12, part_px);
        check_px(&t, 12, 2, near_px);
    }

    /// Mixed linear `Rgba8` and `Rgba32F` MRT attachments take the batched opaque flush
    /// and must match the per-pixel `write_pixel_att` reference, including partial edge
    /// quads and depth-rejected draws on a non-multiple-of-two target.
    #[test]
    fn mrt_mixed_rgba8_and_float_opaque_flush_matches_write_pixel_att() {
        const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = "#version 300 es\nprecision highp float;\nout vec4 a;\nout vec4 b;\nout vec4 c;\n\
             void main() { a = vec4(0.8, 0.4, 0.2, 0.6); b = vec4(0.25, 0.5, 0.75, 1.0); \
             c = vec4(1.0, 0.0, 0.5, 1.0); }";
        let prog = program2(VS2, fs);
        let (w, h) = (17u32, 13u32);
        let make = || {
            let mut t = target(w, h);
            t.colors[0] = Some(ColorPlane::new_rgba8(w, h));
            t.colors[1] = Some(ColorPlane::new_rgba32f(w, h));
            t.colors[2] = Some(ColorPlane::new_rgba8(w, h));
            t
        };
        let mut st = state(w, h);
        st.depth = depth_state();
        st.draw_buffers = [Some(0), Some(1), Some(2), None];
        let render = |state: &DrawState| {
            let mut t = make();
            let mut near = fullscreen(-0.5);
            for v in &mut near {
                v.clip[2] = -0.5;
            }
            draw(PrimitiveMode::Triangles, &near, &prog, state, &mut t);
            // Fully rejected by the near draw's stored depth.
            let far = fullscreen(0.0);
            draw(PrimitiveMode::Triangles, &far, &prog, state, &mut t);
            // Partial triangle with edge quads and partial coverage masks.
            let part = [
                vertex(-1.0, -1.0, -0.75, 1.0),
                vertex(0.0, -1.0, -0.75, 1.0),
                vertex(-1.0, 0.0, -0.75, 1.0),
            ];
            draw(PrimitiveMode::Triangles, &part, &prog, state, &mut t);
            t
        };
        let fast = render(&st);
        let reference = render(&generic_state(st));
        assert_eq!(
            fast.primary_rgba8(),
            reference.primary_rgba8(),
            "attachment 0"
        );
        assert_eq!(fast.depth, reference.depth, "depth");
        assert_eq!(fast.stencil, reference.stencil, "stencil");
        for att in 0..MAX_MRT_OUTPUTS {
            match (fast.colors[att].as_ref(), reference.colors[att].as_ref()) {
                (None, None) => {}
                (Some(ColorPlane::Rgba8(a)), Some(ColorPlane::Rgba8(b))) => {
                    assert_eq!(a.bytes, b.bytes, "rgba8 attachment {att}");
                }
                (Some(ColorPlane::Rgba32F(a)), Some(ColorPlane::Rgba32F(b))) => {
                    assert_eq!(a.len(), b.len(), "float attachment {att} length");
                    for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                        assert_eq!(x.to_bits(), y.to_bits(), "float attachment {att} lane {i}");
                    }
                }
                _ => panic!("attachment {att} format mismatch"),
            }
        }
        // The partial triangle overwrote the lower-left corner and the far draw changed nothing.
        let rgba = fast.primary_rgba8().expect("rgba8 attachment");
        let base = (12 * w as usize + 2) * 4;
        assert_eq!(&rgba[base..base + 4], &[204, 102, 51, 153]);
        let depth = fast.depth.as_ref().expect("depth attachment");
        assert!((depth[12 * w as usize + 2] - 0.125).abs() < 1e-6);
        assert!((depth[10 * w as usize + 10] - 0.25).abs() < 1e-6);
    }

    /// Fast opaque MRT (`Rgba8` + `Rgba32F` + depth) matches the generic per-pixel path
    /// bit-exact, and blend, masked color, and stencil states stay on the generic path.
    #[test]
    fn mrt_opaque_flush_matches_generic_and_bypasses_negative_controls() {
        const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = "#version 300 es\nprecision highp float;\nout vec4 a;\nout vec4 b;\n\
             void main() { a = vec4(0.8, 0.4, 0.2, 1.0); b = vec4(0.25, 0.5, 0.75, 1.0); }";
        let prog = program2(VS2, fs);
        let (w, h) = (9u32, 7u32);
        let make = || {
            let mut t = target(w, h);
            t.colors[0] = Some(ColorPlane::new_rgba8(w, h));
            t.colors[1] = Some(ColorPlane::new_rgba32f(w, h));
            t
        };
        let mut base = state(w, h);
        base.depth = depth_state();
        base.draw_buffers = [Some(0), Some(1), None, None];
        let render = |state: &DrawState| {
            let mut t = make();
            draw(
                PrimitiveMode::Triangles,
                &fullscreen(-0.25),
                &prog,
                state,
                &mut t,
            );
            t
        };
        let assert_same = |a: &RenderTarget, b: &RenderTarget, label: &str| {
            assert_eq!(
                a.primary_rgba8(),
                b.primary_rgba8(),
                "{label}: attachment 0"
            );
            assert_eq!(a.depth, b.depth, "{label}: depth");
            for att in 0..2 {
                match (a.colors[att].as_ref(), b.colors[att].as_ref()) {
                    (Some(ColorPlane::Rgba8(x)), Some(ColorPlane::Rgba8(y))) => {
                        assert_eq!(x.bytes, y.bytes, "{label}: rgba8 attachment {att}");
                    }
                    (Some(ColorPlane::Rgba32F(x)), Some(ColorPlane::Rgba32F(y))) => {
                        assert_eq!(x.len(), y.len(), "{label}: float length {att}");
                        for (i, (u, v)) in x.iter().zip(y.iter()).enumerate() {
                            assert_eq!(u.to_bits(), v.to_bits(), "{label}: float {att} lane {i}");
                        }
                    }
                    _ => panic!("{label}: attachment {att} format mismatch"),
                }
            }
        };

        let fast = render(&base);
        let reference = render(&generic_state(base));
        assert_same(&fast, &reference, "opaque mrt");

        // Blend enabled: one-one onto a zero clear equals the source, but must not take the
        // opaque fast path; compare with the generic reference.
        let mut blend = base;
        blend.blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::Add,
            ..BlendState::default()
        };
        let blended = render(&blend);
        assert_same(&blended, &fast, "blend control");
        assert_same(&blended, &render(&generic_state(blend)), "blend reference");

        // Partial color mask: the masked green channel must stay clear on both planes.
        let mut masked = base;
        masked.color_mask = [true, false, true, true];
        let masked_out = render(&masked);
        let rgba = masked_out.primary_rgba8().expect("rgba8 plane");
        assert_eq!(rgba[0..4], [204, 0, 51, 255], "masked rgba8 pixel");
        let floats = match masked_out.colors[1].as_ref().expect("float plane") {
            ColorPlane::Rgba32F(v) => v,
            _ => panic!("expected Rgba32F"),
        };
        assert_eq!(&floats[0..4], &[0.25, 0.0, 0.75, 1.0], "masked float pixel");
        assert_same(
            &masked_out,
            &render(&generic_state(masked)),
            "mask reference",
        );

        // Stencil test `Never`: the draw must write neither color nor depth.
        let never = StencilFace {
            func: CompareFunc::Never,
            ..StencilFace::default()
        };
        let mut stencilled = base;
        stencilled.stencil = StencilState {
            enabled: true,
            front: never,
            back: never,
        };
        let stencil_out = render(&stencilled);
        assert_eq!(
            stencil_out.primary_rgba8().expect("rgba8"),
            &[0u8; 9 * 7 * 4]
        );
        assert!(stencil_out
            .depth
            .as_ref()
            .expect("depth")
            .iter()
            .all(|&z| z == 1.0));
    }

    /// MRT color outputs and `gl_FragDepth` share one batch without aliasing each other.
    #[test]
    fn mrt_and_frag_depth_use_separate_output_slots() {
        const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = "#version 300 es\nprecision highp float;\n\
             layout(location = 0) out vec4 c0;\nlayout(location = 1) out vec4 c1;\n\
             void main() { c0 = vec4(1.0, 0.0, 0.0, 1.0); c1 = vec4(0.0, 1.0, 0.0, 1.0);\n\
             gl_FragDepth = 0.25; }";
        let prog = program2(VS2, fs);
        assert!(prog.fs.reflection.writes_frag_depth);
        assert_eq!(prog.fs.reflection.color_output_count, 2);
        let verts = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(1.0, 1.0, 0.0, 1.0),
        ];
        let mut t = target(8, 8);
        t.colors[1] = Some(crate::target::ColorPlane::new_rgba8(8, 8));
        let mut st = state(8, 8);
        st.depth = depth_state();
        st.draw_buffers = [Some(0), Some(1), None, None];
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(
            pixel(&t, 6, 6),
            [255, 0, 0, 255],
            "color output 0 stays red"
        );
        let bytes = match t.colors[1].as_ref().expect("second plane") {
            crate::target::ColorPlane::Rgba8(v) => v.clone(),
            _ => panic!("expected an RGBA8 plane"),
        };
        let base = (6 * 8 + 6) * 4;
        assert_eq!(
            &bytes[base..base + 4],
            &[0, 255, 0, 255],
            "output 1 is not depth"
        );
        let depth = t.depth.as_ref().expect("depth buffer");
        assert!(
            (depth[6 * 8 + 6] - 0.25).abs() < 1e-6,
            "wrote {}",
            depth[6 * 8 + 6]
        );
    }

    #[test]
    fn lines_rasterize_a_single_pixel_row() {
        let prog = red();
        let st = state(8, 8);
        let mut t = target(8, 8);
        let verts = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
        draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
        for x in 0..8usize {
            assert_eq!(pixel(&t, x, 4), [255, 0, 0, 255], "line pixel {x}");
        }
        for x in 0..8usize {
            assert_eq!(pixel(&t, x, 3), [0, 0, 0, 0]);
            assert_eq!(pixel(&t, x, 5), [0, 0, 0, 0]);
        }
    }

    #[test]
    fn viewport_and_scissor_clip_the_draw() {
        let prog = red();
        let mut st = state(8, 8);
        st.viewport = Rect {
            x: 2,
            y: 2,
            w: 4,
            h: 4,
        };
        let mut t = target(8, 8);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 3, 3), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 5, 5), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 1, 3), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 6, 3), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 3, 1), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 3, 6), [0, 0, 0, 0]);

        st.scissor = Some(Rect {
            x: 3,
            y: 3,
            w: 2,
            h: 2,
        });
        let mut t = target(8, 8);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 3, 3), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 2, 2), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 5, 3), [0, 0, 0, 0]);
    }

    #[test]
    fn trivial_varying_fast_path_matches_the_vm() {
        let fs = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = v_color; }
"#;
        let mut prog = program(VS_VARY, fs);
        // Force path B: the emptied bytecode would render black through the VM.
        prog.fs.reflection.trivial = Some(TrivialFragment::VaryingColor { varying_slot: 0 });
        prog.fs.ops.clear();
        let st = state(8, 8);
        let mut t = target(8, 8);
        let verts = [
            varying(-1.0, 1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(1.0, 1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(1.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        // Barycentrics at (7.5, 0.5): 0.0625 / 0.875 / 0.0625 for red, red, blue.
        assert_eq!(pixel(&t, 7, 0), [239, 0, 16, 255]);
        assert_eq!(pixel(&t, 0, 7), [0, 0, 0, 0]);

        let mut constant = red();
        let red_bits = [
            1.0f32.to_bits(),
            0.0f32.to_bits(),
            0.0f32.to_bits(),
            1.0f32.to_bits(),
        ];
        constant.fs.reflection.trivial = Some(TrivialFragment::ConstantColor(red_bits));
        constant.fs.ops.clear();
        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &verts, &constant, &st, &mut t);
        assert_eq!(pixel(&t, 7, 0), [255, 0, 0, 255]);
    }

    /// Sampler that echoes the interpolated UV back as RGBA so a test can read the mapping.
    struct UvSampler;

    impl TextureSampler for UvSampler {
        fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            [u, v, Lane4::zero(), Lane4::splat_f32(1.0)]
        }

        fn sample_2d_lod(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn sample_cube(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn texel_fetch_2d(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn texture_size_2d(&self, _: u8, _: i32) -> (f32, f32) {
            (1.0, 1.0)
        }
    }

    #[test]
    fn sampled_opaque_affine_uv_maps_linearly() {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;
        let prog = program(VS, FS);
        assert!(
            matches!(
                prog.fs.reflection.trivial,
                Some(TrivialFragment::Sampled2D { .. })
            ),
            "fragment shader is not a Sampled2D trivial pattern"
        );
        let st = state(8, 8);
        let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
        let corner = |x: f32, y: f32, u: f32, v: f32| varying(x, y, 0.0, 1.0, &[u, v]);
        let verts = [
            corner(-1.0, -1.0, 0.0, 1.0),
            corner(1.0, -1.0, 1.0, 1.0),
            corner(1.0, 1.0, 1.0, 0.0),
            corner(-1.0, -1.0, 0.0, 1.0),
            corner(1.0, 1.0, 1.0, 0.0),
            corner(-1.0, 1.0, 0.0, 0.0),
        ];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &UvSampler,
            &st,
            &mut t,
            &mut vm,
        );
        for y in 0..8usize {
            for x in 0..8usize {
                let u = (x as f32 + 0.5) / 8.0;
                let v = (y as f32 + 0.5) / 8.0;
                let want = [pack_u8(u), pack_u8(v), 0, 255];
                let got = pixel(&t, x, y);
                assert!(
                    got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
                    "pixel ({x}, {y}) = {got:?}, want {want:?}"
                );
            }
        }
    }

    #[test]
    fn varying_order_follows_swapped_winding() {
        // One CCW triangle: a=(-1,-1) red, b=(1,-1) green, c=(0,1) blue.
        // In top-down screen space its signed area is negative, so `push` swaps b/c;
        // the varyings must swap with them or the colors permute.
        let fs = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = v_color; }
"#;
        let prog = program(VS_VARY, fs);
        let st = state(8, 8);
        let mut t = target(8, 8);
        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(1.0, -1.0, 0.0, 1.0, &[0.0, 1.0, 0.0, 1.0]),
            varying(0.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        let near_a = pixel(&t, 0, 7);
        assert!(
            near_a[0] > 200 && near_a[1] < 64 && near_a[2] < 64,
            "near a = {near_a:?}"
        );
        let near_b = pixel(&t, 7, 7);
        assert!(
            near_b[1] > 200 && near_b[0] < 64 && near_b[2] < 64,
            "near b = {near_b:?}"
        );
        let near_c = pixel(&t, 4, 1);
        assert!(
            near_c[2] > 180 && near_c[0] < 64 && near_c[1] < 80,
            "near c = {near_c:?}"
        );
    }

    #[test]
    fn discard_depth_test_writes_only_surviving_pixels() {
        // The first draw fills every pixel at z=0.75; the second discards x < 8 and must
        // leave both color and depth untouched for those lanes while it overwrites the rest.
        const FS: &str = r#"
precision highp float;
void main() {
  if (gl_FragCoord.x < 8.0) discard;
  gl_FragColor = vec4(0.0, 0.0, 1.0, 1.0);
}
"#;
        let fill = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
        let discarding = program(VS_BASIC, FS);
        let mut t = target(16, 16);
        let mut st = state(16, 16);
        st.depth.test_enabled = true;
        let quad = |z: f32| {
            [
                vertex(-1.0, -1.0, z, 1.0),
                vertex(1.0, -1.0, z, 1.0),
                vertex(1.0, 1.0, z, 1.0),
                vertex(-1.0, -1.0, z, 1.0),
                vertex(1.0, 1.0, z, 1.0),
                vertex(-1.0, 1.0, z, 1.0),
            ]
        };
        draw(PrimitiveMode::Triangles, &quad(0.5), &fill, &st, &mut t);
        draw(
            PrimitiveMode::Triangles,
            &quad(0.25),
            &discarding,
            &st,
            &mut t,
        );
        let depth = t.depth.as_ref().expect("depth attachment");
        for y in 0..16usize {
            for x in 0..16usize {
                let want = if x < 8 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
                assert_eq!(pixel(&t, x, y), want, "pixel ({x}, {y})");
                let z = if x < 8 { 0.75 } else { 0.625 };
                assert!((depth[y * 16 + x] - z).abs() < 1e-6, "depth ({x}, {y})");
            }
        }
    }

    /// A cutout draw takes the early-Z tile path: discarded lanes must write neither
    /// color nor depth, surviving lanes must write both, and the output must match the
    /// generic path even when two cutout triangles overlap inside one tile.
    #[test]
    fn discard_zless_respects_early_z_and_matches_generic() {
        const FS: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (v_color.a < 0.5) discard;
    gl_FragColor = vec4(abs(v_color.rgb), 1.0);
}
"#;
        let (w, h) = (16u32, 16u32);
        let cutout = program(VS_VARY, FS);
        let fill = untested_program();
        let r = &cutout.fs.reflection;
        assert!(r.uses_discard && r.trivial.is_none() && r.color_output_count == 1);
        let mut st = state(w, h);
        st.depth = depth_state();
        assert!(opaque_discard_draw(
            &st,
            true,
            1,
            r.uses_discard,
            r.trivial,
            true
        ));
        assert!(!opaque_discard_draw(
            &generic_state(st),
            true,
            1,
            r.uses_discard,
            r.trivial,
            true
        ));

        // Alpha ramps left-to-right across a fullscreen quad, so x < 8 discards.
        let quad = |z: f32, left: [f32; 4], right: [f32; 4]| {
            [
                varying(-1.0, -1.0, z, 1.0, &left),
                varying(1.0, -1.0, z, 1.0, &right),
                varying(1.0, 1.0, z, 1.0, &right),
                varying(-1.0, -1.0, z, 1.0, &left),
                varying(1.0, 1.0, z, 1.0, &right),
                varying(-1.0, 1.0, z, 1.0, &left),
            ]
        };
        let mut cutouts = Vec::new();
        // Window z 0.25 on the right only; the left half discards.
        cutouts.extend_from_slice(&quad(-0.5, [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 1.0, 1.0]));
        // Window z 0.4 on the left only, overlapping the first quad's tile.
        cutouts.extend_from_slice(&quad(-0.2, [0.0, 1.0, 0.0, 1.0], [0.0, 1.0, 0.0, 0.0]));
        let render = |st: &DrawState| {
            let mut t = target(w, h);
            let green = [0.0, 1.0, 0.0, 1.0];
            draw(
                PrimitiveMode::Triangles,
                &quad(0.0, green, green),
                &fill,
                st,
                &mut t,
            );
            draw(PrimitiveMode::Triangles, &cutouts, &cutout, st, &mut t);
            // Nearer than the background but farther than the surviving cutout lane.
            let yellow = [1.0, 1.0, 0.0, 1.0];
            draw(
                PrimitiveMode::Triangles,
                &quad(-0.25, yellow, yellow),
                &fill,
                st,
                &mut t,
            );
            t
        };
        let fast = render(&st);
        let generic = render(&generic_state(st));
        assert_identical(&fast, &generic);
        for x in 0..8usize {
            assert_eq!(pixel(&fast, x, 8), [255, 255, 0, 255], "left pixel ({x})");
        }
        for x in 8..16usize {
            assert_eq!(pixel(&fast, x, 8), [0, 0, 255, 255], "right pixel ({x})");
        }
        let depth = fast.depth.as_ref().expect("depth attachment");
        for x in 0..8usize {
            assert!((depth[8 * 16 + x] - 0.375).abs() < 1e-6, "left depth ({x})");
        }
        for x in 8..16usize {
            assert!((depth[8 * 16 + x] - 0.25).abs() < 1e-6, "right depth ({x})");
        }

        // `LEQUAL` (the three.js default) shares the same early-Z cutout path.
        let mut lequal = st;
        lequal.depth.func = CompareFunc::Lequal;
        assert!(opaque_discard_draw(
            &lequal,
            true,
            1,
            r.uses_discard,
            r.trivial,
            true
        ));
        let fast = render(&lequal);
        assert_identical(&fast, &render(&generic_state(lequal)));
    }

    const VS_UNTESTED: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_UNTESTED: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb, 1.0); }
"#;

    fn untested_program() -> CompiledProgram {
        let prog = program(VS_UNTESTED, FS_UNTESTED);
        assert!(
            prog.fs.reflection.trivial.is_none(),
            "shader must use the VM path"
        );
        prog
    }

    fn colored_quad(color: [f32; 4]) -> [ClipVertex; 6] {
        [
            varying(-1.0, -1.0, 0.0, 1.0, &color),
            varying(1.0, -1.0, 0.0, 1.0, &color),
            varying(1.0, 1.0, 0.0, 1.0, &color),
            varying(-1.0, -1.0, 0.0, 1.0, &color),
            varying(1.0, 1.0, 0.0, 1.0, &color),
            varying(-1.0, 1.0, 0.0, 1.0, &color),
        ]
    }

    /// A no-op stencil test forces the generic tile loop without changing any pixel.
    fn generic_state(mut st: DrawState) -> DrawState {
        st.stencil = StencilState {
            enabled: true,
            front: StencilFace::default(),
            back: StencilFace::default(),
        };
        st
    }

    fn render_untested(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
    ) -> RenderTarget {
        let mut t = target(w, h);
        draw(PrimitiveMode::Triangles, verts, prog, st, &mut t);
        t
    }

    fn assert_identical(a: &RenderTarget, b: &RenderTarget) {
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        assert_eq!(a.primary_rgba8(), b.primary_rgba8());
        assert_eq!(a.depth.as_deref(), b.depth.as_deref());
        assert_eq!(a.stencil.as_deref(), b.stencil.as_deref());
    }

    #[test]
    fn opaque_untested_matches_generic_on_a_70x50_quad() {
        let prog = untested_program();
        let st = state(70, 50);
        assert!(opaque_untested_draw(
            &st,
            true,
            1,
            false,
            prog.fs.reflection.trivial
        ));
        assert!(!opaque_untested_draw(
            &generic_state(st),
            true,
            1,
            false,
            prog.fs.reflection.trivial
        ));
        let verts = colored_quad([0.25, 0.5, 0.75, 1.0]);
        let fast = render_untested(&prog, &st, &verts, 70, 50);
        let generic = render_untested(&prog, &generic_state(st), &verts, 70, 50);
        assert_identical(&fast, &generic);
        // DepthMask stays true by default, but no depth test means no depth or stencil write.
        assert!(fast
            .depth
            .as_ref()
            .is_some_and(|d| d.iter().all(|&z| z == 1.0)));
        assert!(fast
            .stencil
            .as_ref()
            .is_some_and(|s| s.iter().all(|&v| v == 0)));
        // The two-triangle quad shades every pixel exactly once.
        for y in 0..50usize {
            for x in 0..70usize {
                let got = pixel(&fast, x, y);
                assert!(
                    got.iter()
                        .zip([64, 128, 191, 255])
                        .all(|(a, b)| a.abs_diff(b) <= 1),
                    "pixel ({x}, {y}) = {got:?}"
                );
            }
        }
    }

    #[test]
    fn opaque_untested_full_tile_matches_generic() {
        let prog = untested_program();
        let st = state(96, 96);
        assert!(opaque_untested_draw(
            &st,
            true,
            1,
            false,
            prog.fs.reflection.trivial
        ));
        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(3.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(-1.0, 3.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        ];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut fast = target(96, 96);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1);
        let clip = Rect {
            x: 0,
            y: 0,
            w: 96,
            h: 96,
        };
        for ty in 0..3 {
            for tx in 0..3 {
                let tile = Rect {
                    x: tx * 32,
                    y: ty * 32,
                    w: 32,
                    h: 32,
                };
                assert!(
                    tri_covers_tile(&raster.tris[0], tile, clip, 96, 96),
                    "tile ({tx}, {ty}) must take the full-tile shortcut"
                );
            }
        }
        let generic = render_untested(&prog, &generic_state(st), &verts, 96, 96);
        assert_identical(&fast, &generic);
        assert_eq!(pixel(&fast, 48, 48), [255, 0, 0, 255]);
    }

    /// The full-tile strip path precomputes `1 / gl_FragCoord.w` when all vertices share it;
    /// a per-vertex color ramp must stay bit-identical to the per-quad perspective divide.
    #[test]
    fn opaque_untested_full_tile_const_w_matches_generic() {
        let prog = untested_program();
        let st = state(96, 96);
        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(3.0, -1.0, 0.0, 1.0, &[0.0, 1.0, 0.0, 1.0]),
            varying(-1.0, 3.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        let fast = render_untested(&prog, &st, &verts, 96, 96);
        let generic = render_untested(&prog, &generic_state(st), &verts, 96, 96);
        assert_identical(&fast, &generic);
        assert_ne!(pixel(&fast, 8, 8), pixel(&fast, 88, 8));
    }

    /// Covered affine fast path with `gl_FragCoord`, per-vertex varyings, a varying depth,
    /// and a 70x50 target whose edge tiles are only partly inside the viewport. The generic
    /// stencil-forced path is the per-pixel reference.
    #[test]
    fn opaque_untested_covered_affine_matches_generic_with_builtins_and_partial_tiles() {
        const FS_COORD_VARY: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    vec3 c = v_color.rgb + vec3(gl_FragCoord.x, gl_FragCoord.y, gl_FragCoord.z) * 0.01;
    gl_FragColor = vec4(fract(c), gl_FragCoord.w);
}
"#;
        let prog = program(VS_UNTESTED, FS_COORD_VARY);
        assert!(
            prog.fs.reflection.trivial.is_none(),
            "shader must use the VM path"
        );
        assert_ne!(prog.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
        let mut st = state(70, 50);
        // Odd viewport origin makes the tile grid unaligned to quads and leaves a partial
        // bottom row, exercising box-edge and leftover quads in the covered path.
        st.viewport = Rect {
            x: 1,
            y: 1,
            w: 69,
            h: 49,
        };
        assert!(opaque_untested_draw(
            &st,
            true,
            1,
            false,
            prog.fs.reflection.trivial
        ));
        let verts = [
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.2, 0.1, 0.5]),
            varying(3.0, -1.0, 0.5, 1.0, &[0.1, 0.9, 0.3, 0.75]),
            varying(-1.0, 3.0, 0.0, 1.0, &[0.2, 0.3, 0.8, 0.25]),
        ];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut fast = target(70, 50);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        let generic = render_untested(&prog, &generic_state(st), &verts, 70, 50);
        assert_identical(&fast, &generic);
        // Full tiles satisfy `tri_covers_tile`, while the partial 5x17 corner box is
        // covered by `box_interior` and still takes the covered fast path.
        assert_eq!(raster.tris.len(), 1);
        let tri = &raster.tris[0];
        let clip = Rect {
            x: 1,
            y: 0,
            w: 69,
            h: 49,
        };
        assert!(tri_covers_tile(
            tri,
            Rect {
                x: 1,
                y: 0,
                w: 32,
                h: 32
            },
            clip,
            70,
            50
        ));
        assert!(!tri_covers_tile(
            tri,
            Rect {
                x: 65,
                y: 32,
                w: 32,
                h: 32
            },
            clip,
            70,
            50
        ));
        assert!(box_interior(tri, 65, 32, 70, 49));
        assert!(tri_const_inv_inv_w(tri.inv_w).is_some());
    }

    /// Negative control for the covered fast path: a diagonal triangle covers only part of
    /// its clipped box, so it keeps the generic per-quad coverage loop and stays identical.
    #[test]
    fn opaque_untested_uncovered_affine_keeps_generic_coverage() {
        let prog = untested_program();
        let st = state(64, 64);
        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(1.0, -1.0, 0.0, 1.0, &[0.0, 1.0, 0.0, 1.0]),
            varying(-1.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut fast = target(64, 64);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1);
        assert!(!box_interior(&raster.tris[0], 0, 0, 64, 64));
        let generic = render_untested(&prog, &generic_state(st), &verts, 64, 64);
        assert_identical(&fast, &generic);
    }

    /// Overlapping translucent covered quads keep draw order and the fast-blend formula
    /// bit-identical to the generic path, including on partial viewport edge tiles.
    #[test]
    fn blend_fast_overlapping_covered_affine_quads_match_generic() {
        let prog = alpha_program(false);
        let w = 70u32;
        let h = 50u32;
        let mut verts = Vec::new();
        verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (0, 0, 70, 50),
            0.0,
            [0.9, 0.2, 0.1, 0.6],
        ));
        verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (20, 10, 70, 50),
            0.0,
            [0.1, 0.8, 0.2, 0.5],
        ));
        verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (4, 2, 66, 48),
            0.0,
            [0.2, 0.3, 0.9, 0.7],
        ));
        let mut st = state(w, h);
        st.blend = src_alpha_blend(false);
        assert!(matches!(
            blend_fast_kind(&st, true, 1, true),
            BlendFastKind::SrcAlpha { .. }
        ));
        let clear = [0.05, 0.15, 0.25, 1.0];
        let fast = render_blended(&prog, &st, &verts, w, h, clear);
        let generic = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
        assert_identical(&fast, &generic);
    }

    /// Two triangles whose quads overlap inside one tile: the far triangle must flush the
    /// near triangle's queued quads before its depth test, or it overwrites the nearer color.
    #[test]
    fn multi_tri_flushes_overlapping_quads_between_triangles() {
        let prog = untested_program();
        let near = [1.0, 0.0, 0.0, 1.0];
        let far = [0.0, 0.0, 1.0, 1.0];
        let corner = |x: f32, y: f32, z: f32, color: [f32; 4]| varying(x, y, z, 1.0, &color);
        // A 2x2 pixel quad is one batch quad; both of its triangles cover the same pixels.
        let mut verts = Vec::new();
        for z in [-0.5f32, 0.0] {
            let color = if z < -0.25 { near } else { far };
            verts.extend_from_slice(&[
                corner(-1.0, 1.0, z, color),
                corner(-0.5, 1.0, z, color),
                corner(-0.5, 0.5, z, color),
                corner(-1.0, 1.0, z, color),
                corner(-0.5, 0.5, z, color),
                corner(-1.0, 0.5, z, color),
            ]);
        }
        // A no-op stencil forces the generic quad path; the plain state takes the early-Z path.
        let mut zless = state(8, 8);
        zless.depth = depth_state();
        let mut generic = generic_state(zless);
        generic.depth = depth_state();
        let fast = render_untested(&prog, &zless, &verts, 8, 8);
        let reference = render_untested(&prog, &generic, &verts, 8, 8);
        assert_identical(&fast, &reference);
        // The near quad leaves one queued quad behind when its second triangle starts, so the
        // far triangle must flush it before its own depth test reads the cache.
        assert_eq!(pixel(&fast, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&fast, 1, 1), [255, 0, 0, 255]);
        assert_eq!(pixel(&fast, 2, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(&fast, 0, 2), [0, 0, 0, 0]);
        let depth = fast.depth.as_ref().expect("depth attachment");
        assert_eq!(depth[0], 0.25);
        assert_eq!(depth[2], 1.0);
    }

    #[test]
    fn opaque_untested_preserves_painter_order() {
        let prog = untested_program();
        let st = state(64, 64);
        let mut verts = Vec::new();
        verts.extend_from_slice(&colored_quad([1.0, 0.0, 0.0, 1.0]));
        // Right-half quad, drawn second, must win every overlap.
        verts.extend_from_slice(&[
            varying(0.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
            varying(1.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
            varying(1.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
            varying(0.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
            varying(1.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
            varying(0.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ]);
        let fast = render_untested(&prog, &st, &verts, 64, 64);
        let generic = render_untested(&prog, &generic_state(st), &verts, 64, 64);
        assert_identical(&fast, &generic);
        assert_eq!(pixel(&fast, 16, 32), [255, 0, 0, 255]);
        assert_eq!(pixel(&fast, 48, 32), [0, 0, 255, 255]);
    }

    #[test]
    fn opaque_untested_never_bypasses_scissor() {
        let prog = untested_program();
        let mut st = state(96, 96);
        st.scissor = Some(Rect {
            x: 40,
            y: 40,
            w: 20,
            h: 20,
        });
        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(3.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(-1.0, 3.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        ];
        let fast = render_untested(&prog, &st, &verts, 96, 96);
        let generic = render_untested(&prog, &generic_state(st), &verts, 96, 96);
        assert_identical(&fast, &generic);
        // Top-down scissor is x 40..60, y 36..56; the 32x32 tile must not escape it.
        assert_eq!(pixel(&fast, 45, 40), [255, 0, 0, 255]);
        assert_eq!(pixel(&fast, 59, 55), [255, 0, 0, 255]);
        assert_eq!(pixel(&fast, 65, 40), [0, 0, 0, 0]);
        assert_eq!(pixel(&fast, 40, 30), [0, 0, 0, 0]);
        assert_eq!(pixel(&fast, 30, 40), [0, 0, 0, 0]);
    }

    /// Compiles a shader with `n` scalar linear varyings, optionally with an explicit
    /// derivative so a VRS draw selects the coarse super-quad packing.
    fn affine_varying_program(n: usize, derivatives: bool) -> CompiledProgram {
        let mut vs = String::from("precision highp float;\nattribute vec2 a_pos;\n");
        let mut fs = String::from("precision highp float;\n");
        for i in 0..n {
            vs.push_str(&format!("varying float v{i};\n"));
            fs.push_str(&format!("varying float v{i};\n"));
        }
        vs.push_str("void main() {\n");
        for i in 0..n {
            let ax = (i as f32 - n as f32 * 0.5) * 0.02;
            let ay = (i as f32 * 0.7 - 0.3) * 0.02;
            vs.push_str(&format!(
                "  v{i} = a_pos.x * {ax:?} + a_pos.y * {ay:?} + 0.5;\n"
            ));
        }
        vs.push_str("  gl_Position = vec4(a_pos, 0.0, 1.0);\n}\n");
        fs.push_str("void main() {\n  float s = ");
        let weight = 1.0 / n as f32;
        for i in 0..n {
            if i != 0 {
                fs.push_str(" + ");
            }
            fs.push_str(&format!("v{i} * {weight:?}"));
        }
        fs.push_str(";\n");
        if derivatives {
            fs.push_str("  s += dFdx(v0) * 0.01;\n");
        }
        fs.push_str("  gl_FragColor = vec4(s, s * 0.7 + 0.15, s * 0.4 + 0.3, 1.0);\n}\n");
        program(&vs, &fs)
    }

    fn affine_triangle(n: usize) -> Vec<ClipVertex> {
        let big = [
            [-3.0f32, -2.0, 0.0, 1.0],
            [5.0, -3.0, 0.0, 1.0],
            [-1.0, 6.0, 0.0, 1.0],
        ];
        big.iter()
            .map(|&[x, y, z, w]| {
                let slots: Vec<f32> = (0..n)
                    .map(|i| {
                        let ax = (i as f32 - n as f32 * 0.5) * 0.02;
                        let ay = (i as f32 * 0.7 - 0.3) * 0.02;
                        0.5 + x * ax + y * ay
                    })
                    .collect();
                varying(x, y, z, w, &slots)
            })
            .collect()
    }

    /// The direct affine strip path (fine and coarse VRS) must match the generic tile
    /// interpolation within one byte across varying counts 1..8, odd tile grids, and
    /// overlapping triangles that leave a previous triangle's batch pending.
    #[test]
    fn direct_affine_strip_matches_generic_across_varyings_and_vrs() {
        let sizes = [(37u32, 29u32), (53, 31)];
        for n in 1..=8usize {
            let prog = affine_varying_program(n, false);
            assert_eq!(prog.total_varying_slots as usize, n);
            assert!(
                prog.fs.reflection.trivial.is_none(),
                "shader must use the VM path"
            );
            let verts = affine_triangle(n);
            for &(w, h) in &sizes {
                let mut st = state(w, h);
                st.viewport = Rect {
                    x: 1,
                    y: 1,
                    w: w as i32 - 2,
                    h: h as i32 - 2,
                };
                let mut fast = target(w, h);
                let mut raster = Rasterizer::new();
                let mut vm = ShaderVm::new();
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &NullSampler,
                    &st,
                    &mut fast,
                    &mut vm,
                );
                assert!(
                    raster.direct_affine_quads > 0,
                    "fine direct affine path not exercised for {n} varyings on {w}x{h}"
                );
                let generic = render_untested(&prog, &generic_state(st), &verts, w, h);
                assert_pixels_close(&fast, &generic, 1);
                assert!(fast.primary_rgba8().unwrap().iter().any(|&b| b != 0));
            }

            // A small partial triangle in the first tile leaves pending quads before the
            // huge covered triangle starts; the direct path must flush them first.
            let (w, h) = (37u32, 29u32);
            let mut multi = Vec::new();
            for (x, y) in [
                (clip_x(2, w), clip_y(2, h)),
                (clip_x(7, w), clip_y(2, h)),
                (clip_x(2, w), clip_y(5, h)),
            ] {
                let slots: Vec<f32> = (0..n)
                    .map(|i| {
                        let ax = (i as f32 - n as f32 * 0.5) * 0.02;
                        let ay = (i as f32 * 0.7 - 0.3) * 0.02;
                        0.9 + x * ax + y * ay
                    })
                    .collect();
                multi.push(varying(x, y, 0.0, 1.0, &slots));
            }
            multi.extend_from_slice(&verts);
            let mut st = state(w, h);
            st.viewport = Rect {
                x: 1,
                y: 1,
                w: w as i32 - 2,
                h: h as i32 - 2,
            };
            let mut fast = target(w, h);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &multi,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut fast,
                &mut vm,
            );
            assert!(
                raster.direct_affine_quads > 0,
                "multi-triangle direct affine path not exercised for {n} varyings"
            );
            let generic = render_untested(&prog, &generic_state(st), &multi, w, h);
            assert_pixels_close(&fast, &generic, 1);

            // Coarse VRS direct affine path against the generic super-quad path.
            let vprog = affine_varying_program(n, true);
            assert!(
                vprog.fs.uses_explicit_derivatives(),
                "derivative shader must enable coarse VRS"
            );
            let vverts = affine_triangle(n);
            for &(w, h) in &sizes {
                let st = state(w, h);
                let mut fast = target(w, h);
                let mut raster = Rasterizer::new();
                raster.set_vrs_2x2(true);
                let mut vm = ShaderVm::new();
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &vverts,
                    &vprog,
                    &[],
                    &NullSampler,
                    &st,
                    &mut fast,
                    &mut vm,
                );
                assert!(
                    raster.direct_affine_quads > 0,
                    "VRS direct affine path not exercised for {n} varyings on {w}x{h}"
                );
                assert!(raster.vrs_quads_pushed > 0, "VRS must queue quad centres");
                let mut reference = target(w, h);
                let mut ref_raster = Rasterizer::new();
                ref_raster.set_vrs_2x2(true);
                ref_raster.force_vrs_generic = true;
                let mut ref_vm = ShaderVm::new();
                ref_raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &vverts,
                    &vprog,
                    &[],
                    &NullSampler,
                    &st,
                    &mut reference,
                    &mut ref_vm,
                );
                assert_eq!(ref_raster.direct_affine_quads, 0);
                assert_pixels_close(&fast, &reference, 1);
            }
        }
    }

    /// Top-left pixel boundary to clip-space `x` for a `w`-wide target.
    fn clip_x(px: i32, w: u32) -> f32 {
        px as f32 / w as f32 * 2.0 - 1.0
    }

    /// Top-left pixel boundary to clip-space `y` for an `h`-tall target.
    fn clip_y(py: i32, h: u32) -> f32 {
        1.0 - py as f32 / h as f32 * 2.0
    }

    /// The early-Z tile path hoists the per-triangle `z`/`inv_w` splats once per tile and
    /// keeps quad origins instead of per-lane arrays; the generic tile loop must match it
    /// byte for byte across tile seams, scanline rows, and a rejected far triangle.
    #[test]
    fn opaque_zless_matches_generic_across_tiles_and_rows() {
        let prog = untested_program();
        let black = program(VS_BASIC, &fs_const([0.0, 0.0, 0.0, 1.0]));
        let r = &prog.fs.reflection;
        let mut st = state(96, 64);
        st.depth = depth_state();
        // `fast_opaque` requires exactly this draw shape: one opaque output, no stencil,
        // no blend, no discard, and a LESS depth test that also writes.
        assert!(r.trivial.is_none() && !r.uses_discard && r.color_output_count == 1);
        assert!(!st.stencil.enabled && !st.blend.enabled && st.color_mask == [true; 4]);
        assert_eq!(st.draw_buffers[0], Some(0));
        // A non-zero polygon offset makes `interp_depth` take its biased branch.
        st.polygon_offset_enabled = true;
        st.polygon_offset_units = 1.0;

        // One multi-tile triangle with perspective-varying `w`, so `inv_w` and `z` both
        // vary per pixel, then a single-tile near triangle and a far triangle that
        // overlaps the base in the bottom-left quadrant and must lose every early-Z test.
        let big = [
            varying(-1.0, -1.0, -0.6, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(3.0, -1.0, 0.2, 2.0, &[0.0, 1.0, 0.0, 1.0]),
            varying(-1.0, 3.0, -0.2, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        let near = [
            varying(-0.2, -0.1, -0.9, 1.0, &[1.0, 1.0, 0.0, 1.0]),
            varying(0.2, -0.1, -0.9, 1.0, &[1.0, 1.0, 0.0, 1.0]),
            varying(0.2, -0.5, -0.9, 1.0, &[1.0, 1.0, 0.0, 1.0]),
        ];
        let far = [
            varying(
                clip_x(30, 96),
                clip_y(0, 64),
                0.9,
                1.0,
                &[1.0, 0.0, 1.0, 1.0],
            ),
            varying(
                clip_x(95, 96),
                clip_y(10, 64),
                0.9,
                1.0,
                &[1.0, 0.0, 1.0, 1.0],
            ),
            varying(
                clip_x(30, 96),
                clip_y(60, 64),
                0.9,
                1.0,
                &[1.0, 0.0, 1.0, 1.0],
            ),
        ];
        let render = |st: &DrawState| {
            let mut t = target(96, 64);
            // A depth-free black background leaves depth at 1.0 and fills every pixel.
            draw(
                PrimitiveMode::Triangles,
                &fullscreen(0.0),
                &black,
                &state(96, 64),
                &mut t,
            );
            for verts in [&big[..], &near[..], &far[..]] {
                draw(PrimitiveMode::Triangles, verts, &prog, st, &mut t);
            }
            t
        };
        let fast = render(&st);
        let generic = render(&generic_state(st));
        assert_identical(&fast, &generic);
        for y in 0..64usize {
            for x in 0..96usize {
                let p = pixel(&fast, x, y);
                assert_eq!(p[3], 255, "hole at ({x}, {y})");
                if (32..44).contains(&x) && (30..44).contains(&y) {
                    assert!(p[0] < 200 || p[2] < 200, "far leaked at ({x}, {y})");
                }
            }
        }
        assert_eq!(pixel(&fast, 48, 40), [255, 255, 0, 255]);
        let depth = fast.depth.as_ref().expect("depth attachment");
        assert!((depth[40 * 96 + 48] - 0.05).abs() < 1e-5, "near depth");
        // The base triangle's depth ramps across its face, so a wrong `tri_lane` delta
        // or a stale batch depth shows up here; 0.3682813 is its barycentric value at (40, 26).
        assert!(
            (depth[26 * 96 + 40] - 0.368_281_3).abs() < 1e-5,
            "base depth"
        );
        // Outside the base triangle the far triangle is nearest, so it must shade there.
        assert_eq!(pixel(&fast, 88, 13), [255, 0, 255, 255]);
        assert!((depth[13 * 96 + 88] - 0.95).abs() < 1e-5, "far depth");
    }

    /// The trivial-accept loop skips every per-quad edge compare once the clipped box's
    /// four corner samples pass each fill rule. A large depth-tested triangle must stay
    /// byte-identical to the general path, and a triangle crossing a tile seam must not
    /// qualify for the shortcut.
    #[test]
    fn opaque_zless_trivial_accept_matches_generic() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let r = &prog.fs.reflection;
        assert!(r.trivial.is_none() && !r.uses_discard && r.color_output_count == 1);
        assert!(!st.stencil.enabled && !st.blend.enabled && st.color_mask == [true; 4]);
        assert_eq!(st.draw_buffers[0], Some(0));

        // All three edges sit outside the viewport, so every tile box is strictly inside.
        let covering = [
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(3.0, -1.0, 0.5, 1.0, &[0.0, 1.0, 0.0, 1.0]),
            varying(-1.0, 3.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut fast = target(64, 64);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &covering,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1);
        for ty in 0..2 {
            for tx in 0..2 {
                let (x, y) = (tx * 32, ty * 32);
                assert!(
                    box_interior(&raster.tris[0], x, y, x + 32, y + 32),
                    "tile ({tx}, {ty}) must take the trivial-accept branch"
                );
            }
        }
        let generic = render_untested(&prog, &generic_state(st), &covering, 64, 64);
        assert_identical(&fast, &generic);
        assert_eq!(pixel(&fast, 32, 32)[3], 255);
        assert_ne!(pixel(&fast, 8, 8), pixel(&fast, 56, 8));

        // A thin triangle crossing the x = 32 seam: neither touched tile is fully covered.
        let crossing = [
            varying(
                clip_x(20, 64),
                clip_y(16, 64),
                0.0,
                1.0,
                &[1.0, 1.0, 0.0, 1.0],
            ),
            varying(
                clip_x(44, 64),
                clip_y(16, 64),
                0.0,
                1.0,
                &[1.0, 1.0, 0.0, 1.0],
            ),
            varying(
                clip_x(32, 64),
                clip_y(20, 64),
                0.0,
                1.0,
                &[1.0, 1.0, 0.0, 1.0],
            ),
        ];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut fast = target(64, 64);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &crossing,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1);
        for tx in 0..2 {
            let (x, y) = (tx * 32, 16);
            assert!(
                !box_interior(&raster.tris[0], x, y, x + 32, y + 4),
                "seam-crossing tile ({tx}, 0) must keep the general path"
            );
        }
        let generic = render_untested(&prog, &generic_state(st), &crossing, 64, 64);
        assert_identical(&fast, &generic);
    }

    /// `gl_FragCoord.z` and `.w` are packed per quad from the batch vectors; a stale or
    /// mis-shifted lane would show up as the wrong channel at either half of the target.
    #[test]
    fn frag_coord_builtins_pack_per_quad() {
        const FS: &str = r#"
precision highp float;
void main() { gl_FragColor = vec4(gl_FragCoord.w, gl_FragCoord.z, 0.0, 1.0); }
"#;
        let prog = program(VS_BASIC, FS);
        assert!(prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_W) != 0);
        assert!(prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0);
        let mut st = state(16, 16);
        st.depth = depth_state();
        // The left half is at w=1, z=-0.5; the right half at w=2, z=0.5 (clip z scaled by w).
        let verts = [
            vertex(-1.0, -1.0, -0.5, 1.0),
            vertex(0.0, -1.0, -0.5, 1.0),
            vertex(0.0, 1.0, -0.5, 1.0),
            vertex(-1.0, -1.0, -0.5, 1.0),
            vertex(0.0, 1.0, -0.5, 1.0),
            vertex(-1.0, 1.0, -0.5, 1.0),
            vertex(0.0, -2.0, 0.5, 2.0),
            vertex(2.0, -2.0, 0.5, 2.0),
            vertex(2.0, 2.0, 0.5, 2.0),
            vertex(0.0, -2.0, 0.5, 2.0),
            vertex(2.0, 2.0, 0.5, 2.0),
            vertex(0.0, 2.0, 0.5, 2.0),
        ];
        let fast = render_untested(&prog, &st, &verts, 16, 16);
        let generic = render_untested(&prog, &generic_state(st), &verts, 16, 16);
        assert_identical(&fast, &generic);
        // 1/w = 1 and 0.5; window z = 0.25 and 0.625.
        assert_eq!(pixel(&fast, 4, 8), [255, 64, 0, 255]);
        assert_eq!(pixel(&fast, 12, 8), [128, 159, 0, 255]);
    }

    /// A multi-tile base triangle plus one single-tile quad per tile must cover every
    /// pixel: a missing (triangle, tile) bin pair would leave its pixels unshaded.
    #[test]
    fn binner_visits_single_and_multi_tile_triangles() {
        let (w, h) = (96u32, 64u32);
        let base = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
        let prog = untested_program();
        let st = state(w, h);
        let mut t = target(w, h);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &base,
            &st,
            &mut t,
        );
        let mut verts = Vec::new();
        let mut probes = Vec::new();
        for ty in 0..2i32 {
            for tx in 0..3i32 {
                let color = [0.0, (tx as f32 + 1.0) / 4.0, (ty as f32 + 1.0) / 2.0, 1.0];
                let (x0, y0) = (tx * 32 + 12, ty * 32 + 12);
                let (x1, y1) = (x0 + 8, y0 + 8);
                let corner =
                    |px: i32, py: i32| varying(clip_x(px, w), clip_y(py, h), 0.0, 1.0, &color);
                for (px, py) in [(x0, y0), (x1, y0), (x1, y1), (x0, y0), (x1, y1), (x0, y1)] {
                    verts.push(corner(px, py));
                }
                probes.push((x0 + 4, y0 + 4, color));
            }
        }
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        for y in 0..h as usize {
            for x in 0..w as usize {
                assert_eq!(pixel(&t, x, y)[3], 255, "unshaded pixel ({x}, {y})");
            }
        }
        for (x, y, color) in probes {
            let want = color.map(pack_u8);
            assert_eq!(
                pixel(&t, x as usize, y as usize),
                want,
                "quad at ({x}, {y})"
            );
        }
    }

    const FS_VARY_ALPHA: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(abs(v_color.rgb), v_color.a); }
"#;

    const FS_VARY_ALPHA_DISCARD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (v_color.a < 0.25) discard;
    gl_FragColor = vec4(abs(v_color.rgb), v_color.a);
}
"#;

    /// `blendFunc(SRC_ALPHA, ONE_MINUS_SRC_ALPHA)`, optionally the separate-alpha form.
    fn src_alpha_blend(alpha_one: bool) -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: if alpha_one {
                BlendFactor::One
            } else {
                BlendFactor::SrcAlpha
            },
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        }
    }

    /// `blendFunc(ONE, ONE_MINUS_SRC_ALPHA)` for RGB and alpha.
    fn premult_blend() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        }
    }

    /// `blendFunc(ONE, ONE)`: additive blending.
    fn one_one_blend() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        }
    }

    /// `blendFunc(SRC_ALPHA, ONE)`: additive alpha blending, with the alpha pair chosen.
    fn src_alpha_one_blend(alpha: SrcAlphaOneAlpha) -> BlendState {
        let (src_alpha, dst_alpha) = match alpha {
            SrcAlphaOneAlpha::SrcAlpha => (BlendFactor::SrcAlpha, BlendFactor::One),
            SrcAlphaOneAlpha::One => (BlendFactor::One, BlendFactor::One),
            SrcAlphaOneAlpha::Keep => (BlendFactor::Zero, BlendFactor::One),
        };
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::One,
            src_alpha,
            dst_alpha,
            ..BlendState::default()
        }
    }

    /// `blendFunc(DST_COLOR, ZERO)`: multiply blending.
    fn multiply_blend() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::DstColor,
            dst_rgb: BlendFactor::Zero,
            src_alpha: BlendFactor::DstColor,
            dst_alpha: BlendFactor::Zero,
            ..BlendState::default()
        }
    }

    /// `blendEquation(MIN)` with factors the equation must ignore.
    fn min_blend() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            eq_rgb: BlendEquation::Min,
            eq_alpha: BlendEquation::Min,
            ..BlendState::default()
        }
    }

    /// `blendEquation(MAX)` with factors the equation must ignore.
    fn max_blend() -> BlendState {
        BlendState {
            eq_rgb: BlendEquation::Max,
            eq_alpha: BlendEquation::Max,
            ..min_blend()
        }
    }

    /// `blendFuncSeparate(SRC_ALPHA, ONE_MINUS_SRC_ALPHA, ZERO, ONE)` with `Add`.
    fn src_alpha_keep_alpha_blend() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::Zero,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        }
    }

    /// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA` `Add`, alpha `ONE`/`ONE_MINUS_SRC_ALPHA`
    /// with `ReverseSubtract`, the `rast/blend-separate-func` shape.
    fn src_alpha_alpha_reverse_blend() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::ReverseSubtract,
            ..BlendState::default()
        }
    }

    fn alpha_program(discard: bool) -> CompiledProgram {
        let fs = if discard {
            FS_VARY_ALPHA_DISCARD
        } else {
            FS_VARY_ALPHA
        };
        let prog = program(VS_VARY, fs);
        assert!(
            prog.fs.reflection.trivial.is_none(),
            "shader must use the VM path"
        );
        prog
    }

    /// Pixel-aligned translucent quad in clip space, as two triangles.
    fn translucent_quad(
        w: u32,
        h: u32,
        rect: (i32, i32, i32, i32),
        z: f32,
        color: [f32; 4],
    ) -> [ClipVertex; 6] {
        let (x0, y0, x1, y1) = rect;
        let corner = |px: i32, py: i32| varying(clip_x(px, w), clip_y(py, h), z, 1.0, &color);
        [
            corner(x0, y0),
            corner(x1, y0),
            corner(x1, y1),
            corner(x0, y0),
            corner(x1, y1),
            corner(x0, y1),
        ]
    }

    fn render_blended(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        clear: [f32; 4],
    ) -> RenderTarget {
        let mut t = target(w, h);
        t.clear_color(clear, [true; 4], None);
        draw(PrimitiveMode::Triangles, verts, prog, st, &mut t);
        t
    }

    /// Renders `Lines` with the batched or the per-pixel `shade_one` path.
    fn render_lines(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        clear: [f32; 4],
        batched: bool,
    ) -> RenderTarget {
        let mut t = target(w, h);
        t.clear_color(clear, [true; 4], None);
        let mut raster = Rasterizer::new();
        raster.set_line_batching(batched);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Lines,
            verts,
            prog,
            &[],
            &NullSampler,
            st,
            &mut t,
            &mut vm,
        );
        t
    }

    fn assert_pixels_close(a: &RenderTarget, b: &RenderTarget, max_diff: u8) {
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        for y in 0..a.height as usize {
            for x in 0..a.width as usize {
                let (p, q) = (pixel(a, x, y), pixel(b, x, y));
                for c in 0..4 {
                    assert!(
                        p[c].abs_diff(q[c]) <= max_diff,
                        "pixel ({x}, {y}) channel {c}: {} vs {}",
                        p[c],
                        q[c]
                    );
                }
            }
        }
    }

    fn blend_cases(w: u32, h: u32, color_a: [f32; 4], color_b: [f32; 4]) -> Vec<ClipVertex> {
        let mut verts = Vec::new();
        verts.extend_from_slice(&translucent_quad(w, h, (3, 2, 41, 30), -0.5, color_a));
        verts.extend_from_slice(&translucent_quad(w, h, (20, 10, 66, 47), 0.0, color_b));
        // A third triangle over a partial bottom-right tile, discarded where it is faint.
        verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (50, 25, 69, 49),
            -0.8,
            [0.9, 0.9, 0.1, 0.1],
        ));
        // Out-of-range shader output pins the unclamped formula against the scalar path.
        verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (5, 6, 60, 44),
            -0.2,
            [1.6, -0.4, 0.5, 1.3],
        ));
        verts
    }

    #[test]
    fn simd_alpha_blend_matches_scalar_reference_src_alpha() {
        let (w, h) = (70u32, 50u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let color_a = [0.8, 0.1, 0.2, 0.5];
        let color_b = [0.1, 0.6, 0.9, 0.4];
        for alpha_one in [false, true] {
            for discard in [false, true] {
                let funcs = [
                    None,
                    Some(CompareFunc::Less),
                    Some(CompareFunc::Lequal),
                    Some(CompareFunc::Always),
                ];
                for func in funcs {
                    for force in [false, true] {
                        let prog = alpha_program(discard);
                        let mut st = state(w, h);
                        st.blend = src_alpha_blend(alpha_one);
                        st.force_opaque_alpha = force;
                        if let Some(func) = func {
                            st.depth = DepthState {
                                test_enabled: true,
                                write_mask: true,
                                func,
                                ..DepthState::default()
                            };
                        }
                        assert_ne!(
                            blend_fast_kind(&st, true, 1, true),
                            BlendFastKind::None,
                            "case must exercise the SIMD path: alpha_one={alpha_one} \
                             discard={discard}"
                        );
                        let verts = blend_cases(w, h, color_a, color_b);
                        let fast = render_blended(&prog, &st, &verts, w, h, clear);
                        let reference =
                            render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                        assert_pixels_close(&fast, &reference, 0);
                        assert_eq!(fast.depth, reference.depth);
                        // The discarded quad must leave its faint pixels untouched.
                        if discard {
                            assert_eq!(pixel(&fast, 68, 48), pixel(&reference, 68, 48));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn simd_alpha_blend_matches_scalar_reference_premultiplied() {
        let (w, h) = (70u32, 50u32);
        let clear = [0.3, 0.2, 0.1, 1.0];
        let verts = blend_cases(w, h, [0.4, 0.1, 0.05, 0.5], [0.05, 0.3, 0.45, 0.4]);
        let prog = alpha_program(false);
        for func in [None, Some(CompareFunc::Less), Some(CompareFunc::Lequal)] {
            for force in [false, true] {
                let mut st = state(w, h);
                st.blend = premult_blend();
                st.force_opaque_alpha = force;
                if let Some(func) = func {
                    st.depth = DepthState {
                        test_enabled: true,
                        write_mask: true,
                        func,
                        ..DepthState::default()
                    };
                }
                assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
                let fast = render_blended(&prog, &st, &verts, w, h, clear);
                let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                assert_pixels_close(&fast, &reference, 0);
                assert_eq!(fast.depth, reference.depth);
            }
        }
    }

    /// Additive, multiply, MIN and MAX must all keep the 4-wide cached flush bit-identical
    /// to the scalar `blend_rgba` path, including forced alpha and a depth test.
    #[test]
    fn simd_alpha_blend_matches_scalar_reference_additive_multiply_min_max() {
        let (w, h) = (70u32, 50u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
        let prog = alpha_program(false);
        let kinds = [
            (one_one_blend(), BlendFastKind::OneOne),
            (multiply_blend(), BlendFastKind::Multiply),
            (min_blend(), BlendFastKind::Min),
            (max_blend(), BlendFastKind::Max),
        ];
        for (blend, kind) in kinds {
            for func in [None, Some(CompareFunc::Less), Some(CompareFunc::Lequal)] {
                for force in [false, true] {
                    let mut st = state(w, h);
                    st.blend = blend;
                    st.force_opaque_alpha = force;
                    if let Some(func) = func {
                        st.depth = DepthState {
                            test_enabled: true,
                            write_mask: true,
                            func,
                            ..DepthState::default()
                        };
                    }
                    assert_eq!(blend_fast_kind(&st, true, 1, true), kind);
                    let fast = render_blended(&prog, &st, &verts, w, h, clear);
                    let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                    assert_pixels_close(&fast, &reference, 0);
                    assert_eq!(fast.depth, reference.depth);
                }
            }
        }
    }

    /// Additive `SRC_ALPHA`/`ONE` RGB blending must keep the 4-wide cached flush
    /// bit-identical to the scalar `blend_rgba` path for every alpha factor pair.
    #[test]
    fn simd_alpha_blend_matches_scalar_reference_additive_src_alpha_one() {
        let (w, h) = (70u32, 50u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
        let prog = alpha_program(false);
        let alphas = [
            SrcAlphaOneAlpha::SrcAlpha,
            SrcAlphaOneAlpha::One,
            SrcAlphaOneAlpha::Keep,
        ];
        for alpha in alphas {
            let blend = src_alpha_one_blend(alpha);
            for func in [
                None,
                Some(CompareFunc::Less),
                Some(CompareFunc::Lequal),
                Some(CompareFunc::Always),
            ] {
                for force in [false, true] {
                    let mut st = state(w, h);
                    st.blend = blend;
                    st.force_opaque_alpha = force;
                    if let Some(func) = func {
                        st.depth = DepthState {
                            test_enabled: true,
                            write_mask: true,
                            func,
                            ..DepthState::default()
                        };
                    }
                    assert_eq!(
                        blend_fast_kind(&st, true, 1, true),
                        BlendFastKind::SrcAlphaOne { alpha }
                    );
                    let fast = render_blended(&prog, &st, &verts, w, h, clear);
                    let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                    assert_pixels_close(&fast, &reference, 0);
                    assert_eq!(fast.depth, reference.depth);
                }
            }
        }
        // Negative control: an alpha pair outside the three collapses to the general path.
        let mut other = src_alpha_one_blend(SrcAlphaOneAlpha::One);
        other.dst_alpha = BlendFactor::OneMinusSrcAlpha;
        let mut st = state(w, h);
        st.blend = other;
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
    }

    /// The two separate-alpha SIMD formulas must stay bit-identical to `blend_rgba`,
    /// including a depth test and forced alpha.
    #[test]
    fn simd_alpha_blend_matches_scalar_reference_separate_alpha() {
        let (w, h) = (70u32, 50u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
        let prog = alpha_program(false);
        let kinds = [
            (
                src_alpha_keep_alpha_blend(),
                BlendFastKind::SrcAlphaKeepAlpha,
            ),
            (
                src_alpha_alpha_reverse_blend(),
                BlendFastKind::SrcAlphaAlphaReverse,
            ),
        ];
        for (blend, kind) in kinds {
            for func in [
                None,
                Some(CompareFunc::Less),
                Some(CompareFunc::Lequal),
                Some(CompareFunc::Always),
            ] {
                for force in [false, true] {
                    let mut st = state(w, h);
                    st.blend = blend;
                    st.force_opaque_alpha = force;
                    if let Some(func) = func {
                        st.depth = DepthState {
                            test_enabled: true,
                            write_mask: true,
                            func,
                            ..DepthState::default()
                        };
                    }
                    assert_eq!(blend_fast_kind(&st, true, 1, true), kind);
                    let fast = render_blended(&prog, &st, &verts, w, h, clear);
                    let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                    assert_pixels_close(&fast, &reference, 0);
                    assert_eq!(fast.depth, reference.depth);
                }
            }
        }
    }

    #[test]
    fn simd_alpha_blend_preserves_background_on_full_tile() {
        let (w, h) = (64u32, 64u32);
        let clear = [40.0 / 255.0, 80.0 / 255.0, 120.0 / 255.0, 1.0];
        let src = [1.0, 0.0, 0.0, 0.5];
        let prog = alpha_program(false);
        let mut st = state(w, h);
        st.blend = src_alpha_blend(false);
        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &src),
            varying(3.0, -1.0, 0.0, 1.0, &src),
            varying(-1.0, 3.0, 0.0, 1.0, &src),
        ];
        // Prove every tile takes the full-tile shortcut that must not skip the load.
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut fast = target(w, h);
        fast.clear_color(clear, [true; 4], None);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1);
        let clip = Rect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        };
        for ty in 0..2 {
            for tx in 0..2 {
                let tile = Rect {
                    x: tx * 32,
                    y: ty * 32,
                    w: 32,
                    h: 32,
                };
                assert!(
                    tri_covers_tile(&raster.tris[0], tile, clip, w as i32, h as i32),
                    "tile ({tx}, {ty}) must take the full-tile shortcut"
                );
            }
        }
        let expected = blend_rgba(src, clear, &st.blend).map(pack_u8);
        for (x, y) in [(16usize, 16usize), (48, 16), (16, 48), (48, 48)] {
            assert_eq!(
                pixel(&fast, x, y),
                expected,
                "background lost at ({x}, {y})"
            );
        }
        // A skipped load would blend against black instead of the cleared background.
        assert_ne!(pixel(&fast, 32, 32), [128, 0, 0, 64]);
        let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
        assert_identical(&fast, &reference);
    }

    #[test]
    fn non_standard_blend_equation_stays_on_general_path() {
        let (w, h) = (8u32, 8u32);
        let clear = [0.2, 0.4, 0.6, 1.0];
        let src = [0.8, 0.3, 0.1, 0.5];
        let prog = program(VS_BASIC, &fs_const(src));
        let verts = fullscreen(0.0);
        let cases = [
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::One,
                eq_rgb: BlendEquation::ReverseSubtract,
                eq_alpha: BlendEquation::ReverseSubtract,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::One,
                eq_rgb: BlendEquation::Subtract,
                eq_alpha: BlendEquation::Subtract,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::ConstantColor,
                dst_rgb: BlendFactor::Zero,
                src_alpha: BlendFactor::ConstantAlpha,
                dst_alpha: BlendFactor::Zero,
                constant_color: [0.5, 0.25, 0.75, 0.5],
                ..BlendState::default()
            },
        ];
        for blend in cases {
            let mut st = state(w, h);
            st.blend = blend;
            assert_eq!(
                blend_fast_kind(&st, true, 1, true),
                BlendFastKind::None,
                "non-standard blend must stay on the general path"
            );
            let fast = render_blended(&prog, &st, &verts, w, h, clear);
            let expected = blend_rgba(src, clear, &blend).map(pack_u8);
            assert_eq!(pixel(&fast, 4, 4), expected, "blend {blend:?}");
        }
        // The standard families are still recognized, so the check above is meaningful.
        let mut st = state(w, h);
        st.blend = src_alpha_blend(true);
        assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
        st.blend = premult_blend();
        assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
        st.blend = one_one_blend();
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::OneOne);
        st.blend = multiply_blend();
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Multiply);
        // DstAlpha scales alpha exactly like DstColor, so it shares the multiply formula.
        st.blend = BlendState {
            src_alpha: BlendFactor::DstAlpha,
            ..multiply_blend()
        };
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Multiply);
        // `src_a = ONE` is a different alpha formula, so it must stay general.
        st.blend = BlendState {
            src_alpha: BlendFactor::One,
            ..multiply_blend()
        };
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
        st.blend = min_blend();
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Min);
        st.blend = max_blend();
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Max);
    }

    /// `LEQUAL` is the Three.js and MapLibre default: it must take the early-Z fast path
    /// and overwrite equal depth, while `LESS` still rejects it.
    #[test]
    fn lequal_takes_the_early_z_fast_path_and_overwrites_equal_depth() {
        let prog = untested_program();
        let r = &prog.fs.reflection;
        let red = [1.0, 0.0, 0.0, 1.0];
        let blue = [0.0, 0.0, 1.0, 1.0];
        let mut st = state(16, 16);
        st.depth = depth_state();
        assert!(
            opaque_draw(&st, true, 1, r.uses_discard, r.trivial, true),
            "LESS fast path"
        );

        let render = |st: &DrawState| {
            let mut t = target(16, 16);
            draw(
                PrimitiveMode::Triangles,
                &colored_quad(red),
                &prog,
                st,
                &mut t,
            );
            draw(
                PrimitiveMode::Triangles,
                &colored_quad(blue),
                &prog,
                st,
                &mut t,
            );
            t
        };
        let less = render(&st);
        let less_reference = render(&generic_state(st));
        assert_identical(&less, &less_reference);
        assert_eq!(
            pixel(&less, 8, 8),
            [255, 0, 0, 255],
            "LESS must keep the first color"
        );
        assert!((less.depth.as_ref().expect("depth")[8 * 16 + 8] - 0.5).abs() < 1e-6);

        st.depth.func = CompareFunc::Lequal;
        assert!(
            opaque_draw(&st, true, 1, r.uses_discard, r.trivial, true),
            "LEQUAL fast path"
        );
        let lequal = render(&st);
        let lequal_reference = render(&generic_state(st));
        assert_identical(&lequal, &lequal_reference);
        assert_eq!(
            pixel(&lequal, 8, 8),
            [0, 0, 255, 255],
            "LEQUAL must overwrite equal depth"
        );

        // Negative control: funcs outside the fast path stay on the generic loop and
        // still reject equal depth (NOTEQUAL must keep the first color).
        st.depth.func = CompareFunc::Notequal;
        assert!(!opaque_draw(&st, true, 1, r.uses_discard, r.trivial, true));
        let notequal = render(&st);
        assert_eq!(
            pixel(&notequal, 8, 8),
            [255, 0, 0, 255],
            "NOTEQUAL must reject equal depth"
        );
        let notequal_reference = render(&generic_state(st));
        assert_identical(&notequal, &notequal_reference);
    }

    /// A near-plane clip replaces an endpoint's position, so its varyings must be
    /// interpolated at the clipped endpoint rather than carried from the original one.
    #[test]
    fn near_clipped_line_interpolates_clipped_endpoint_varyings() {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_zw;
attribute float a_p;
varying float v_p;
void main() { v_p = a_p; gl_Position = vec4(a_pos, a_zw.x, a_zw.y); }
"#;
        const FS: &str = r#"
precision highp float;
varying float v_p;
void main() { gl_FragColor = vec4(v_p, 0.0, 0.0, 1.0); }
"#;
        let prog = program(VS, FS);
        assert_eq!(prog.total_varying_slots, 1);
        let st = state(8, 8);
        // `a` sits behind the near plane, so clipping puts its varying at 2/3 and its
        // position at x = 5.33; using the raw endpoint would start the ramp at 0.
        let a = varying(-1.0, 0.0, -3.0, 1.0, &[0.0]);
        let b = varying(1.0, 0.0, 0.0, 1.0, &[1.0]);
        let mut t = target(8, 8);
        draw(PrimitiveMode::Lines, &[a, b], &prog, &st, &mut t);
        assert_eq!(
            pixel(&t, 4, 4),
            [0, 0, 0, 0],
            "clipped-away pixel must stay clear"
        );
        let start = pixel(&t, 5, 4)[0] as i32;
        let end = pixel(&t, 7, 4)[0] as i32;
        assert!(
            (start - 170).abs() <= 2,
            "clipped start red = {start}, want 170"
        );
        assert!((end - 227).abs() <= 2, "clipped end red = {end}, want 227");

        // Negative control: an unclipped line keeps interpolating end to end.
        let mut t = target(8, 8);
        let plain = [varying(-1.0, 0.0, 0.0, 1.0, &[0.0]), b];
        draw(PrimitiveMode::Lines, &plain, &prog, &st, &mut t);
        let mid = pixel(&t, 5, 4)[0] as i32;
        assert!((mid - 159).abs() <= 2, "unclipped red = {mid}, want 159");
        assert_eq!(pixel(&t, 0, 4), [0, 0, 0, 255]);
    }

    /// Geometry past `z = w` is cut at the far plane; without the clip the top half of
    /// this triangle would draw with its depth flattened to 1.0.
    #[test]
    fn far_plane_clips_triangles_instead_of_flattening_them() {
        let prog = red();
        let st = state(16, 16);
        let drawn = [255, 0, 0, 255];
        let clear = [0, 0, 0, 0];
        let crossing = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(0.0, 1.0, 2.0, 1.0),
        ];
        let mut t = target(16, 16);
        draw(PrimitiveMode::Triangles, &crossing, &prog, &st, &mut t);
        assert_clean(&t, drawn, clear);
        assert_eq!(pixel(&t, 8, 8), drawn, "in-front half must draw");
        assert_eq!(pixel(&t, 8, 12), drawn);
        assert_eq!(pixel(&t, 0, 15), drawn);
        assert_eq!(pixel(&t, 8, 7), clear, "pixel past the far plane");
        assert_eq!(pixel(&t, 8, 4), clear, "pixel past the far plane");

        // A triangle entirely beyond the far plane covers no pixel at all.
        let beyond = [
            vertex(-1.0, -1.0, 2.0, 1.0),
            vertex(1.0, -1.0, 2.0, 1.0),
            vertex(0.0, 1.0, 2.0, 1.0),
        ];
        let mut t = target(16, 16);
        draw(PrimitiveMode::Triangles, &beyond, &prog, &st, &mut t);
        assert_clean(&t, drawn, clear);
        for y in 0..16usize {
            for x in 0..16usize {
                assert_eq!(
                    pixel(&t, x, y),
                    clear,
                    "pixel ({x}, {y}) beyond the far plane"
                );
            }
        }

        // Negative control: an in-frustum triangle keeps every pixel it covers.
        let inside = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(0.0, 1.0, 0.0, 1.0),
        ];
        let mut t = target(16, 16);
        draw(PrimitiveMode::Triangles, &inside, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 8, 4), drawn);
        assert_eq!(pixel(&t, 8, 15), drawn);
    }

    /// A line endpoint past `z = w` is cut at the far plane, so the segment stops where
    /// its depth reaches 1.0 instead of covering the whole row.
    #[test]
    fn far_plane_clips_lines() {
        let prog = red();
        let st = state(8, 8);
        let drawn = [255, 0, 0, 255];
        let clear = [0, 0, 0, 0];
        // The far plane meets this line at clip x = 0, i.e. screen x = 4.
        let verts = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 2.0, 1.0)];
        let mut t = target(8, 8);
        draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
        for x in 0..=4usize {
            assert_eq!(pixel(&t, x, 4), drawn, "in-front line pixel {x}");
        }
        for x in 5..8usize {
            assert_eq!(pixel(&t, x, 4), clear, "line past the far plane at {x}");
        }

        // Negative control: the same line in front of the far plane spans the target.
        let mut t = target(8, 8);
        let flat = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
        draw(PrimitiveMode::Lines, &flat, &prog, &st, &mut t);
        for x in 0..8usize {
            assert_eq!(pixel(&t, x, 4), drawn, "unclipped line pixel {x}");
        }
    }

    /// `lineWidth = 2` is two pixels wide, not three: the old `round((w - 1) / 2)` span
    /// covered the sample row plus one pixel on each side.
    #[test]
    fn line_width_two_draws_exactly_two_pixels() {
        let prog = red();
        let mut st = state(8, 8);
        let verts = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
        let drawn = [255, 0, 0, 255];
        let clear = [0, 0, 0, 0];

        st.line_width = 2.0;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
        for x in 0..8usize {
            assert_eq!(pixel(&t, x, 4), drawn, "row 4 at {x}");
            assert_eq!(pixel(&t, x, 5), drawn, "row 5 at {x}");
            assert_eq!(pixel(&t, x, 3), clear, "row 3 at {x}");
            assert_eq!(pixel(&t, x, 6), clear, "row 6 at {x}");
        }

        // Negative controls: width 1 stays one pixel and width 3 stays three.
        st.line_width = 1.0;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
        for x in 0..8usize {
            assert_eq!(pixel(&t, x, 4), drawn, "width 1 row 4 at {x}");
        }
        assert_eq!(pixel(&t, 4, 3), clear);
        assert_eq!(pixel(&t, 4, 5), clear);

        st.line_width = 3.0;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
        for x in 0..8usize {
            for y in 3..=5usize {
                assert_eq!(pixel(&t, x, y), drawn, "width 3 pixel ({x}, {y})");
            }
        }
        assert_eq!(pixel(&t, 4, 2), clear);
        assert_eq!(pixel(&t, 4, 6), clear);
    }

    /// The 16-lane line batch must match the per-pixel `shade_one` path byte for byte:
    /// widths 1/2/4, near clipping, depth, blend, forced alpha, discard and builtins.
    #[test]
    fn batched_lines_match_per_pixel_reference() {
        let (w, h) = (32u32, 16u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let prog = alpha_program(false);
        let red = [1.0, 0.0, 0.0, 1.0];
        let blue = [0.0, 0.0, 1.0, 1.0];
        let line =
            |x0: i32, y0: i32, x1: i32, y1: i32, c0: [f32; 4], c1: [f32; 4], z0: f32, z1: f32| {
                [
                    varying(clip_x(x0, w), clip_y(y0, h), z0, 1.0, &c0),
                    varying(clip_x(x1, w), clip_y(y1, h), z1, 1.0, &c1),
                ]
            };
        let check = |name: &str, prog: &CompiledProgram, st: &DrawState, verts: &[ClipVertex]| {
            let batched = render_lines(prog, st, verts, w, h, clear, true);
            let reference = render_lines(prog, st, verts, w, h, clear, false);
            assert_identical(&batched, &reference);
            assert!(
                batched.primary_rgba8().is_some(),
                "{name}: missing color plane"
            );
        };

        let horizontal = line(0, 4, 32, 4, red, blue, 0.0, 0.0);
        for width in [1.0, 2.0, 4.0] {
            let mut st = state(w, h);
            st.line_width = width;
            check("horizontal", &prog, &st, &horizontal);
        }
        // Width 4 spans four rows: `lo = -1`, `hi = 2` around the sample row.
        let mut st = state(w, h);
        st.line_width = 4.0;
        let solid = line(0, 4, 32, 4, red, red, 0.0, 0.0);
        let wide = render_lines(&prog, &st, &solid, w, h, clear, true);
        for x in 0..w as usize {
            for y in 3..=6usize {
                assert_eq!(pixel(&wide, x, y), [255, 0, 0, 255], "width 4 ({x}, {y})");
            }
            assert_eq!(
                pixel(&wide, x, 2),
                [13, 38, 64, 255],
                "width 4 row 2 at {x}"
            );
            assert_eq!(
                pixel(&wide, x, 7),
                [13, 38, 64, 255],
                "width 4 row 7 at {x}"
            );
        }

        check(
            "vertical",
            &prog,
            &st,
            &line(8, 0, 8, 16, red, blue, 0.0, 0.0),
        );
        check(
            "diagonal",
            &prog,
            &st,
            &line(2, 1, 30, 15, red, blue, 0.0, 0.0),
        );
        // The first endpoint is behind the near plane, so clipping rewrites its position.
        check(
            "near-clipped",
            &prog,
            &st,
            &line(0, 4, 32, 4, red, blue, -3.0, 0.0),
        );

        let mut depth = state(w, h);
        depth.depth = depth_state();
        let overlap = [
            varying(clip_x(0, w), clip_y(4, h), -0.5, 1.0, &red),
            varying(clip_x(32, w), clip_y(4, h), -0.5, 1.0, &red),
            varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &blue),
            varying(clip_x(32, w), clip_y(4, h), 0.0, 1.0, &blue),
        ];
        check("depth", &prog, &depth, &overlap);

        let mut blend = state(w, h);
        blend.blend = src_alpha_blend(false);
        check("blend", &prog, &blend, &horizontal);
        blend.force_opaque_alpha = true;
        check("force-alpha", &prog, &blend, &horizontal);

        let mut scissor = state(w, h);
        scissor.scissor = Some(Rect {
            x: 3,
            y: 2,
            w: 20,
            h: 6,
        });
        check("scissor", &prog, &scissor, &horizontal);

        let mut stencil = state(w, h);
        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 5,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        stencil.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        check("stencil", &prog, &stencil, &horizontal);

        // A varying alpha below 0.25 discards half of the line.
        let discard = alpha_program(true);
        let fade = [
            varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.0, 0.0, 0.0]),
            varying(clip_x(32, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        ];
        check("discard", &discard, &state(w, h), &fade);

        // `gl_FragCoord` and `gl_FragCoord.w` are per-lane in the batch.
        const FS_COORD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    gl_FragColor = vec4(gl_FragCoord.x / 32.0, gl_FragCoord.y / 16.0,
                        gl_FragCoord.w, gl_FragCoord.z);
}
"#;
        let coord = program(VS_VARY, FS_COORD);
        let mut coord_st = state(w, h);
        coord_st.depth = depth_state();
        check(
            "frag-coord",
            &coord,
            &coord_st,
            &line(0, 4, 32, 4, red, blue, -0.5, 0.5),
        );
    }

    /// `compact_for_program` empties `fs.ops`, so the line guard must read the reflection
    /// flag: sampling/derivative shaders stay per-pixel, a pure-ALU shader keeps batching.
    #[test]
    fn compacted_line_shaders_keep_quad_neighbour_guards() {
        const VS_UV: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in vec2 a_uv;
out vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        // A tinted sample is not the `Sampled2D` trivial pattern, so batching may engage.
        const FS_SAMPLE: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main() { fragColor = texture(u_tex, v_uv) * vec4(0.5, 0.5, 0.5, 1.0); }
"#;
        // `dFdx`/`dFdy` read the other lanes of the 2x2 quad.
        const FS_DERIV: &str = r#"#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 fragColor;
void main() {
    vec2 dx = dFdx(v_uv);
    vec2 dy = dFdy(v_uv);
    fragColor = vec4(dx.x, dy.y, 0.0, 1.0);
}
"#;

        struct LineProbe {
            calls: core::cell::Cell<u32>,
            mixed: core::cell::Cell<u32>,
        }
        impl TextureSampler for LineProbe {
            fn sample_2d(&self, _s: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
                [u, v, Lane4::zero(), Lane4::splat_f32(1.0)]
            }
            fn sample_2d_16(
                &self,
                _s: u8,
                u: &Lane16,
                v: &Lane16,
                _active: &Lane16,
                out: &mut [Lane16; 4],
            ) {
                self.calls.set(self.calls.get() + 1);
                // The per-pixel path splats one varying into every lane, so a mixed
                // quad would prove the batched 2x2 path (and a wrong implicit LOD).
                let u_lanes = u.to_array();
                if u_lanes.iter().any(|x| x.to_bits() != u_lanes[0].to_bits()) {
                    self.mixed.set(self.mixed.get() + 1);
                }
                out[0] = *u;
                out[1] = *v;
                out[2] = Lane16::zero();
                out[3] = Lane16::splat_f32(1.0);
            }
            fn sample_2d_lod(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
                [Lane4::zero(); 4]
            }
            fn sample_cube(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
                [Lane4::zero(); 4]
            }
            fn texel_fetch_2d(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
                [Lane4::zero(); 4]
            }
            fn texture_size_2d(&self, _: u8, _: i32) -> (f32, f32) {
                (1.0, 1.0)
            }
        }

        let (w, h) = (32u32, 16u32);
        let verts = [
            varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &[0.0, 0.5]),
            varying(clip_x(32, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.5]),
        ];
        let render = |prog: &CompiledProgram, sampler: &dyn TextureSampler| {
            let mut t = target(w, h);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Lines,
                &verts,
                prog,
                &[],
                sampler,
                &state(w, h),
                &mut t,
                &mut vm,
            );
            (t, raster.batch.last_line_batched)
        };

        // Textured shader: compaction empties `ops`, but the reflection flag still fires.
        let mut sampled = program2(VS_UV, FS_SAMPLE);
        sampled.fs.compact_for_program();
        assert!(
            sampled.fs.ops.is_empty(),
            "link lowering must empty the wide stream"
        );
        assert!(
            sampled.fs.reflection.needs_quad_neighbours,
            "sampling needs quad neighbours"
        );
        assert!(
            !sampled.fs.uses_explicit_derivatives(),
            "a compacted sampler has no derivative op"
        );
        let probe = LineProbe {
            calls: 0.into(),
            mixed: 0.into(),
        };
        let (sampled_t, sampled_batched) = render(&sampled, &probe);
        assert!(
            !sampled_batched,
            "textured lines must not use the 16-lane batch"
        );
        assert!(
            probe.calls.get() > 0,
            "textured lines must sample per pixel"
        );
        assert_eq!(
            probe.mixed.get(),
            0,
            "per-pixel lines must splat one UV into all lanes"
        );
        assert_eq!(pixel(&sampled_t, 0, 4)[3], 255, "the line must be shaded");

        // Derivative shader: the per-pixel path splats one varying into all lanes, so
        // both derivatives are exactly zero; the batched path would differ.
        let mut deriv = program2(VS_UV, FS_DERIV);
        deriv.fs.compact_for_program();
        assert!(
            deriv.fs.reflection.needs_quad_neighbours,
            "dFdx reads neighbouring lanes"
        );
        assert!(
            deriv.fs.uses_explicit_derivatives(),
            "RareMath keeps the wide stream, so the derivative flag survives compaction"
        );
        let (deriv_t, deriv_batched) = render(&deriv, &NullSampler);
        assert!(
            !deriv_batched,
            "derivative lines must not use the 16-lane batch"
        );
        for x in 0..w as usize {
            assert_eq!(
                pixel(&deriv_t, x, 4),
                [0, 0, 0, 255],
                "dFdx/dFdy must be zero at {x}"
            );
        }

        // Negative control: a compacted pure-ALU shader still takes the 16-lane batch.
        let mut alu = alpha_program(false);
        alu.fs.compact_for_program();
        assert!(alu.fs.fast_ops.is_some(), "pure ALU must lower");
        assert!(
            !alu.fs.reflection.needs_quad_neighbours,
            "pure ALU reads no quad neighbours"
        );
        let (_, alu_batched) = render(&alu, &NullSampler);
        assert!(alu_batched, "pure-ALU lines must keep the 16-lane batch");
    }

    /// GLSL measures `dFdy` down the window, so both `gl_FragCoord` derivatives are `+1.0`.
    /// A `-1.0` here inverts `cross(dFdx(v), dFdy(v))` and every flat-shaded normal.
    #[test]
    fn gl_frag_coord_derivatives_point_down_the_window() {
        const VS_POS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS_DERIV: &str = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(dFdx(gl_FragCoord.x), dFdy(gl_FragCoord.y), 0.0, 1.0); }
"#;
        let (w, h) = (8u32, 8u32);
        let prog = program2(VS_POS, FS_DERIV);
        let verts = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(3.0, -1.0, 0.0, 1.0),
            vertex(-1.0, 3.0, 0.0, 1.0),
        ];
        let mut t = target(w, h);
        draw(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &state(w, h),
            &mut t,
        );
        for y in 0..h as usize {
            for x in 0..w as usize {
                assert_eq!(
                    pixel(&t, x, y),
                    [255, 255, 0, 255],
                    "derivative sign at ({x}, {y})"
                );
            }
        }
    }

    /// A two-output line shader must reach `flush_mrt` with every attached plane intact.
    #[test]
    fn batched_lines_write_every_mrt_plane() {
        const VS2: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in vec4 a_color;
out vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS2: &str = r#"#version 300 es
precision highp float;
in vec4 v_color;
out vec4 a;
out vec4 b;
void main() { a = v_color; b = vec4(1.0 - v_color.r, 0.5, v_color.b, 1.0); }
"#;
        let (w, h) = (16u32, 16u32);
        let prog = program2(VS2, FS2);
        let st = DrawState {
            draw_buffers: [Some(0), Some(1), None, None],
            ..state(w, h)
        };
        let verts = [
            varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(clip_x(16, w), clip_y(4, h), 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        let render = |batched: bool| {
            let mut t = target(w, h);
            t.colors[1] = Some(ColorPlane::new_rgba8(w, h));
            let mut raster = Rasterizer::new();
            raster.set_line_batching(batched);
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Lines,
                &verts,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            t
        };
        let fast = render(true);
        let reference = render(false);
        assert_identical(&fast, &reference);
        let plane = |t: &RenderTarget| match t.colors[1].as_ref().expect("second plane") {
            ColorPlane::Rgba8(v) => v.clone(),
            _ => panic!("expected an RGBA8 plane"),
        };
        assert_eq!(plane(&fast), plane(&reference));
        assert!(
            plane(&fast).iter().any(|b| *b != 0),
            "second plane stayed empty"
        );
    }

    /// A near-eye `w` makes the screen deltas huge, so the f32 area products overflow and
    /// `inf - inf` is NaN; the triangle must still rasterize and cover the viewport.
    #[test]
    fn near_eye_triangle_survives_f32_area_overflow() {
        let prog = red();
        let st = state(16, 16);
        let drawn = [255, 0, 0, 255];
        // The near-eye vertex lands near (1e20, -1e20) px; the other two land at
        // (-1e5, 1e5) and (1e5, 1e5) px, so the whole target is inside the triangle.
        let a = vertex(1.25e14, 1.25e14, 0.0, 1e-5);
        let b = vertex(-12501.0, -12499.0, 0.0, 1.0);
        let c = vertex(12499.0, -12499.0, 0.0, 1.0);
        let project = |v: &ClipVertex| project_clip(v.clip, &st, 16.0).expect("projects").0;
        let (pa, pb, pc) = (project(&a), project(&b), project(&c));
        let area32 = (pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0]);
        assert!(
            !area32.is_finite(),
            "the f32 area must overflow for this case: {area32}"
        );

        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut t = target(16, 16);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &[a, b, c],
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1, "near-eye triangle was dropped");
        assert_eq!(
            raster.tris[0].min,
            [0, 0],
            "prepared triangle must span the viewport"
        );
        assert_eq!(raster.tris[0].max, [16, 16]);
        assert!(raster.tris[0].inv_area.is_finite() && raster.tris[0].inv_area > 0.0);
        for y in 0..16usize {
            for x in 0..16usize {
                assert_eq!(
                    pixel(&t, x, y),
                    drawn,
                    "near-eye triangle missed ({x}, {y})"
                );
            }
        }

        // Negative control: a non-finite vertex is still rejected rather than binned.
        let inf = [vertex(f32::INFINITY, 0.0, 0.0, 1.0), b, c];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut t = target(16, 16);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &inf,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(raster.tris.is_empty(), "infinite vertex must not be binned");
    }

    /// An over-budget triangle batch is rejected before bins are allocated or pixels painted.
    #[test]
    fn scratch_budget_rejects_oversized_batch() {
        let prog = red();
        let budget = 1024 * 1024;
        let tri = [
            vertex(-1.0, -1.0, 0.0, 1.0),
            vertex(1.0, -1.0, 0.0, 1.0),
            vertex(1.0, 1.0, 0.0, 1.0),
        ];
        let verts: Vec<ClipVertex> = (0..10_000).flat_map(|_| tri).collect();
        let mut raster = Rasterizer::new();
        raster.set_max_scratch_bytes(budget);
        let mut vm = ShaderVm::new();
        let mut t = target(1024, 1024);
        let st = state(1024, 1024);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(raster.last_draw_oom(), "over-budget draw must report OOM");
        assert_eq!(
            pixel(&t, 512, 512),
            [0, 0, 0, 0],
            "rejected draw writes no pixels"
        );
        let allocated = raster.tris.capacity() * core::mem::size_of::<PreparedTri>()
            + raster.vary.capacity() * core::mem::size_of::<f32>()
            + raster.tri_tiles.capacity() * core::mem::size_of::<[i32; 4]>()
            + raster.bin_counts.capacity() * core::mem::size_of::<u32>()
            + raster.bin_tris.capacity() * core::mem::size_of::<u32>()
            + raster.sort_a.capacity() * core::mem::size_of::<u64>()
            + raster.sort_b.capacity() * core::mem::size_of::<u64>();
        assert!(
            allocated <= budget,
            "scratch allocated {allocated} B over {budget} B"
        );

        // Negative control: a small triangle under the same cap draws and reports no OOM.
        let mut raster = Rasterizer::new();
        raster.set_max_scratch_bytes(budget);
        let mut vm = ShaderVm::new();
        let mut t = target(8, 8);
        let st = state(8, 8);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &tri,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(!raster.last_draw_oom(), "small draw must fit the cap");
        assert_eq!(pixel(&t, 6, 6), [255, 0, 0, 255]);
    }

    /// A huge point or line draw must stop at `MAX_POINT_LINE_QUADS_PER_DRAW` instead of
    /// shading every vertex, and report the truncation without panicking.
    #[test]
    fn point_and_line_draws_truncate_at_the_quad_budget() {
        let prog = red();
        let st = state(128, 128);
        let point = |size: f32| {
            let mut v = vertex(0.0, 0.0, 0.0, 1.0);
            v.point_size = size;
            v
        };
        // 4096 max-size points is the 121k x 64x64 CPU-bomb shape; the cap is lowered
        // here so the test proves truncation without shading millions of quads.
        let points: Vec<ClipVertex> = (0..4096).map(|_| point(MAX_POINT_SIZE)).collect();
        let mut raster = Rasterizer::new();
        raster.set_max_point_line_quads(32);
        let mut vm = ShaderVm::new();
        let mut t = target(128, 128);
        raster.draw_primitives(
            PrimitiveMode::Points,
            &points,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.last_draw_oom(),
            "point draw must stop at the quad cap"
        );
        assert_eq!(
            pixel(&t, 32, 32),
            [255, 0, 0, 255],
            "the first quads must still shade"
        );

        // 256 long segments would shade 32k line fragments; the cap stops the first one.
        let mut lines = Vec::new();
        for y in 0..256i32 {
            lines.push(vertex(clip_x(0, 128), clip_y(y % 128, 128), 0.0, 1.0));
            lines.push(vertex(clip_x(128, 128), clip_y(y % 128, 128), 0.0, 1.0));
        }
        let mut raster = Rasterizer::new();
        raster.set_max_point_line_quads(32);
        let mut t = target(128, 128);
        raster.draw_primitives(
            PrimitiveMode::Lines,
            &lines,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.last_draw_oom(),
            "line draw must stop at the quad cap"
        );
        assert_eq!(
            pixel(&t, 0, 0),
            [255, 0, 0, 255],
            "the first fragments must still shade"
        );

        // Negative control: a small point fits the cap and reports no OOM.
        let mut raster = Rasterizer::new();
        raster.set_max_point_line_quads(32);
        let mut t = target(128, 128);
        raster.draw_primitives(
            PrimitiveMode::Points,
            &[point(4.0)],
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(!raster.last_draw_oom(), "small point draw must fit the cap");
    }

    /// Solid and VM opaque draws must store alpha 255 on written pixels only.
    #[test]
    fn force_opaque_alpha_opaque_paths_write_255() {
        const FS: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb, 0.25); }
"#;
        let solid = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.25]));
        let vm = program(VS_VARY, FS);
        let quad = translucent_quad(8, 8, (0, 0, 4, 8), 0.0, [1.0, 0.0, 0.0, 1.0]);
        // A depthless target keeps `needs_depth` false, so the solid draw takes the packed
        // byte path and the VM draw takes the untested opaque batch.
        let plain_target = || RenderTarget::new(8, 8, false, false).expect("render target");
        for prog in [&solid, &vm] {
            let mut st = state(8, 8);
            st.force_opaque_alpha = true;
            let mut t = plain_target();
            draw(PrimitiveMode::Triangles, &quad, prog, &st, &mut t);
            assert_eq!(pixel(&t, 1, 4), [255, 0, 0, 255], "forced opaque alpha");
            assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0], "untouched pixel changed");

            // Negative control: the shader's 0.25 alpha survives when nothing forces it.
            let mut plain = state(8, 8);
            plain.force_opaque_alpha = false;
            let mut t = plain_target();
            draw(PrimitiveMode::Triangles, &quad, prog, &plain, &mut t);
            assert_eq!(
                pixel(&t, 1, 4)[3],
                64,
                "shader alpha must survive when not forced"
            );
        }
    }

    /// The SIMD alpha-blend path must store alpha 255 while keeping the blended RGB.
    #[test]
    fn force_opaque_alpha_blend_path_writes_255() {
        let prog = alpha_program(false);
        let verts = translucent_quad(8, 8, (0, 0, 4, 8), 0.0, [1.0, 0.0, 0.0, 0.5]);
        let mut st = state(8, 8);
        st.blend = src_alpha_blend(false);
        st.force_opaque_alpha = true;
        let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 1, 4), [128, 0, 0, 255], "forced blend alpha");
        assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0], "untouched pixel changed");

        st.force_opaque_alpha = false;
        let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(
            pixel(&t, 1, 4),
            [128, 0, 0, 64],
            "blend alpha without the flag"
        );
    }

    /// The discard fast path must force alpha only on surviving lanes.
    #[test]
    fn force_opaque_alpha_discard_path_writes_255() {
        let prog = alpha_program(true);
        let left = [1.0, 0.0, 0.0, 0.0];
        let right = [1.0, 0.0, 0.0, 0.5];
        let verts = [
            varying(clip_x(0, 8), clip_y(0, 8), 0.0, 1.0, &left),
            varying(clip_x(8, 8), clip_y(0, 8), 0.0, 1.0, &right),
            varying(clip_x(8, 8), clip_y(8, 8), 0.0, 1.0, &right),
            varying(clip_x(0, 8), clip_y(0, 8), 0.0, 1.0, &left),
            varying(clip_x(8, 8), clip_y(8, 8), 0.0, 1.0, &right),
            varying(clip_x(0, 8), clip_y(8, 8), 0.0, 1.0, &left),
        ];
        let mut st = state(8, 8);
        st.depth = depth_state();
        st.force_opaque_alpha = true;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(
            pixel(&t, 1, 4),
            [0, 0, 0, 0],
            "discarded lane must stay untouched"
        );
        assert_eq!(pixel(&t, 6, 4)[3], 255, "forced discard alpha");

        st.force_opaque_alpha = false;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        let kept = pixel(&t, 6, 4)[3];
        assert!(
            kept > 0 && kept < 255,
            "shader alpha must survive when not forced: {kept}"
        );
        assert_eq!(
            pixel(&t, 1, 4),
            [0, 0, 0, 0],
            "discarded lane must stay untouched"
        );
    }

    /// Points and lines commit through `shade_one`, which must force alpha too.
    #[test]
    fn force_opaque_alpha_points_and_lines_write_255() {
        let prog = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.25]));
        let mut st = state(8, 8);
        st.force_opaque_alpha = true;
        let mut p = vertex(0.0, 0.0, 0.0, 1.0);
        p.point_size = 4.0;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Points, &[p], &prog, &st, &mut t);
        assert_eq!(pixel(&t, 3, 3), [255, 0, 0, 255], "forced point alpha");
        assert_eq!(pixel(&t, 0, 0), [0, 0, 0, 0], "untouched pixel changed");

        let line = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
        let mut t = target(8, 8);
        draw(PrimitiveMode::Lines, &line, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255], "forced line alpha");
        assert_eq!(pixel(&t, 4, 3), [0, 0, 0, 0], "untouched pixel changed");

        st.force_opaque_alpha = false;
        let mut t = target(8, 8);
        draw(PrimitiveMode::Points, &[p], &prog, &st, &mut t);
        assert_eq!(pixel(&t, 3, 3)[3], 64, "point alpha without the flag");
        let mut t = target(8, 8);
        draw(PrimitiveMode::Lines, &line, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 4, 4)[3], 64, "line alpha without the flag");
    }

    /// A forced opaque write leaves `a = 255` for a later `DST_ALPHA` factor to read.
    #[test]
    fn force_opaque_alpha_feeds_later_dst_alpha_blend() {
        let red = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.25]));
        let blue = program(VS_BASIC, &fs_const([0.0, 0.0, 1.0, 0.25]));
        let keep_dst = BlendState {
            enabled: true,
            src_rgb: BlendFactor::Zero,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::Zero,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        };
        let render = |force: bool| {
            let mut st = state(8, 8);
            st.force_opaque_alpha = force;
            let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
            draw(
                PrimitiveMode::Triangles,
                &left_half_quad(),
                &red,
                &st,
                &mut t,
            );
            st.force_opaque_alpha = false;
            st.blend = keep_dst;
            draw(
                PrimitiveMode::Triangles,
                &left_half_quad(),
                &blue,
                &st,
                &mut t,
            );
            t
        };
        let opaque = render(true);
        assert_eq!(
            pixel(&opaque, 1, 4),
            [255, 0, 0, 255],
            "stored dst alpha must be 255"
        );
        assert_eq!(
            pixel(&opaque, 6, 4),
            [0, 0, 0, 0],
            "untouched pixel changed"
        );
        // Negative control: a shader alpha left in the buffer drives the later factor.
        let translucent = render(false);
        assert_eq!(
            pixel(&translucent, 1, 4)[3],
            64,
            "dst alpha must be the stored 0.25"
        );
    }

    /// Barycentrics of one sample point, matching the per-quad edge evaluation order.
    fn bary(tri: &PreparedTri, x: f32, y: f32) -> [f32; 3] {
        let e = tri.edges();
        let e0 = x * e[0].a + (y * e[0].b + e[0].c);
        let e1 = x * e[1].a + (y * e[1].b + e[1].c);
        let e2 = x * e[2].a + (y * e[2].b + e[2].c);
        [e1 * tri.inv_area, e2 * tri.inv_area, e0 * tri.inv_area]
    }

    /// The two-weight form needs the `v0 * (1 / gl_FragCoord.w)` base term: dropping it
    /// (assuming `pw0 + pw1 + pw2 == 1`) inverts a perspective varying.
    #[test]
    fn perspective_two_weight_needs_the_base_term() {
        let prog = program2(VS_P, FS_P);
        let verts = [
            varying(-1.0, -1.0, 0.0, 1.0, &[1.0]),
            varying(3.0, -3.0, 0.0, 2.0, &[0.0]),
            varying(-3.0, 3.0, 0.0, 4.0, &[0.0]),
        ];
        let mut st = state(8, 8);
        st.depth = depth_state();
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut fast = target(8, 8);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1);
        let tri = raster.tris[0];
        let w = bary(&tri, 2.5, 3.5);
        let inv_w = w[0] * tri.inv_w[0] + w[1] * tri.inv_w[1] + w[2] * tri.inv_w[2];
        let inv_inv_w = 1.0 / inv_w;
        let pw1 = w[1] * inv_inv_w;
        let pw2 = w[2] * inv_inv_w;
        let (a, b, c) = (1.0 * tri.inv_w[0], 0.0, 0.0);
        let exact = a * inv_inv_w + (b - a) * pw1 + (c - a) * pw2;
        let naive = a + (b - a) * pw1 + (c - a) * pw2;
        assert!(
            (exact - naive).abs() > 0.1,
            "case must separate the forms: {exact} vs {naive}"
        );
        let got = pixel(&fast, 2, 3)[0] as i32;
        let want = pack_u8(exact) as i32;
        assert!((got - want).abs() <= 1, "rendered {got}, want {want}");
        assert!(
            (got - pack_u8(naive) as i32).abs() > 1,
            "naive identity must not match"
        );
        // The generic tile path must agree byte for byte on the same varying.
        let generic = render_untested(&prog, &generic_state(st), &verts, 8, 8);
        assert_identical(&fast, &generic);
    }

    /// The pre-scaled two-weight form must stay within one 8-bit step of the old
    /// premultiplied three-term form, including triangles with extreme `w` ratios.
    #[test]
    fn normalized_weights_match_the_premultiplied_form_within_one_lsb() {
        let w_sets = [
            [1.0f32, 2.0, 4.0],
            [0.5, 3.0, 17.0],
            [1.0, 1.0001, 1.0002],
            [0.01, 1.0, 100.0],
        ];
        let values = [
            [1.0f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.25, 0.5, 0.75],
            [1.0, 1.0, 1.0],
        ];
        let samples = [
            (0.0f32, 0.0f32),
            (0.5, 0.5),
            (0.25, 0.5),
            (0.75, 0.25),
            (0.1, 0.8),
        ];
        let mut worst = 0i32;
        for iw in w_sets {
            for v in values {
                for (b0, b1) in samples {
                    let w = [b0, b1, 1.0 - b0 - b1];
                    let inv_w = w[0] * iw[0] + w[1] * iw[1] + w[2] * iw[2];
                    let inv_inv_w = 1.0 / inv_w;
                    let a = v[0] * iw[0];
                    let d1 = v[1] * iw[1] - a;
                    let d2 = v[2] * iw[2] - a;
                    let old = a * inv_inv_w + d1 * (w[1] * inv_inv_w) + d2 * (w[2] * inv_inv_w);
                    // Same association as the raster loop: pre-scaled delta times `pw`.
                    let new = v[0]
                        + ((v[1] - v[0]) * iw[1]) * (w[1] * inv_inv_w)
                        + ((v[2] - v[0]) * iw[2]) * (w[2] * inv_inv_w);
                    let delta = (pack_u8(old) as i32 - pack_u8(new) as i32).abs();
                    worst = worst.max(delta);
                    assert!(
                        delta <= 1,
                        "old {old} new {new} for iw {iw:?} v {v:?} w {w:?}"
                    );
                }
            }
        }
        assert_eq!(
            worst, 0,
            "pre-scaled form must be bit-identical, got {worst} LSB"
        );
    }

    /// The sampled-opaque path divides the two-weight plane by `1/w`; an affine
    /// interpolation of the same UVs would land on a different texel.
    #[test]
    fn sampled_opaque_perspective_uv_matches_the_plane() {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;
        let prog = program(VS, FS);
        assert!(
            matches!(
                prog.fs.reflection.trivial,
                Some(TrivialFragment::Sampled2D { .. })
            ),
            "fragment shader is not a Sampled2D trivial pattern"
        );
        let st = state(8, 8);
        let corner = |x: f32, y: f32, w: f32, u: f32, v: f32| varying(x, y, 0.0, w, &[u, v]);
        // `u = 1` at both `w != 1` vertices, so the value is independent of the winding swap.
        let verts = [
            corner(-1.0, -1.0, 1.0, 0.0, 1.0),
            corner(3.0, -3.0, 2.0, 1.0, 1.0),
            corner(-3.0, 3.0, 4.0, 1.0, 0.0),
        ];
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &UvSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(raster.tris.len(), 1);
        let tri = raster.tris[0];
        let w = bary(&tri, 2.5, 3.5);
        let inv_w = w[0] * tri.inv_w[0] + w[1] * tri.inv_w[1] + w[2] * tri.inv_w[2];
        let u_num = 0.0 * tri.inv_w[0] * w[0] + tri.inv_w[1] * w[1] + tri.inv_w[2] * w[2];
        let exact_u = u_num / inv_w;
        let got = pixel(&t, 2, 3)[0] as i32;
        let want = pack_u8(exact_u) as i32;
        assert!((got - want).abs() <= 1, "u = {got}, want {want}");
        // Negative control: the affine (unprojected) barycentric value is a different texel.
        assert!(
            (got - pack_u8(w[1] + w[2]) as i32).abs() > 1,
            "affine u must not match"
        );
    }

    /// A VM-path shader that passes the varying alpha through, so blending sees it.
    fn varying_program() -> CompiledProgram {
        const FS: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = v_color; }
"#;
        program(VS_VARY, FS)
    }

    /// One draw call in a differential sequence.
    struct TestDraw<'a> {
        mode: PrimitiveMode,
        verts: &'a [ClipVertex],
        prog: &'a CompiledProgram,
        state: &'a DrawState,
    }

    /// Renders `draws` on one target, optionally forcing the per-pixel untiled path.
    fn render_sequence(
        w: u32,
        h: u32,
        force_untiled: bool,
        setup: impl Fn(&mut RenderTarget),
        draws: &[TestDraw<'_>],
    ) -> (RenderTarget, usize) {
        let mut t = target(w, h);
        setup(&mut t);
        let mut raster = Rasterizer::new();
        raster.set_force_untiled(force_untiled);
        let mut vm = ShaderVm::new();
        let mut rows = 0;
        for draw in draws {
            raster.draw_primitives(
                draw.mode,
                draw.verts,
                draw.prog,
                &[],
                &NullSampler,
                draw.state,
                &mut t,
                &mut vm,
            );
            rows = raster.store_rows_written;
        }
        (t, rows)
    }

    /// Asserts the tiled path (dirty-row stores, clean-tile loads) matches the per-pixel path.
    fn assert_tiled_matches_untiled(
        w: u32,
        h: u32,
        setup: impl Fn(&mut RenderTarget) + Copy,
        draws: &[TestDraw<'_>],
    ) -> (RenderTarget, usize) {
        let (tiled, rows) = render_sequence(w, h, false, setup, draws);
        let (untiled, _) = render_sequence(w, h, true, setup, draws);
        assert_identical(&tiled, &untiled);
        (tiled, rows)
    }

    fn blend_src_alpha() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        }
    }

    #[test]
    fn fully_occluded_draw_stores_no_rows() {
        let prog = untested_program();
        let mut st = state(32, 32);
        st.depth = depth_state();
        let mut near = colored_quad([1.0, 0.0, 0.0, 1.0]);
        for v in &mut near {
            v.clip[2] = -0.5;
        }
        let mut far = colored_quad([0.0, 1.0, 0.0, 1.0]);
        for v in &mut far {
            v.clip[2] = 0.5;
        }

        let mut t = target(32, 32);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &near,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.store_rows_written > 0,
            "the first draw must store its rows"
        );
        let color = t.primary_rgba8().unwrap().to_vec();
        let depth = t.depth.clone().unwrap();
        let stencil = t.stencil.clone().unwrap();

        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &far,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(
            raster.store_rows_written, 0,
            "a fully occluded draw stored rows"
        );
        assert_eq!(raster.cache.dirty_color, 0);
        assert_eq!(raster.cache.dirty_depth, 0);
        assert_eq!(raster.cache.dirty_stencil, 0);
        assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
        assert_eq!(t.depth.as_ref().unwrap(), &depth);
        assert_eq!(t.stencil.as_ref().unwrap(), &stencil);

        let (reference, _) = render_sequence(
            32,
            32,
            true,
            |_| {},
            &[
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &near,
                    prog: &prog,
                    state: &st,
                },
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &far,
                    prog: &prog,
                    state: &st,
                },
            ],
        );
        assert_identical(&t, &reference);
    }

    #[test]
    fn clean_tile_load_matches_untiled_after_clear() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = colored_quad([0.25, 0.5, 0.75, 1.0]);
        let setup = |t: &mut RenderTarget| {
            t.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
            t.clear_depth(0.75, true, None);
        };
        let mut probe = target(64, 64);
        setup(&mut probe);
        assert!(probe.is_color0_tile_clean(0, 0));
        assert!(probe.is_depth_tile_clean(0, 0));
        assert_eq!(probe.clear_color0_val(), [51, 102, 153, 255]);
        assert_eq!(probe.clear_depth_val(), 0.75);

        let (tiled, rows) = assert_tiled_matches_untiled(
            64,
            64,
            setup,
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }],
        );
        assert!(rows > 0, "the draw must store the rows it wrote");
        // Storing a tile must drop its clean bit, so a later draw cannot fill it back.
        assert!(!tiled.is_color0_tile_clean(0, 0));
        assert!(!tiled.is_depth_tile_clean(0, 0));
        assert_eq!(pixel(&tiled, 10, 10), [64, 128, 191, 255]);
    }

    #[test]
    fn clean_tile_load_matches_untiled_for_alpha_blend() {
        let prog = varying_program();
        let mut st = state(64, 64);
        st.blend = blend_src_alpha();
        let verts = colored_quad([0.0, 0.0, 1.0, 0.5]);
        let setup = |t: &mut RenderTarget| {
            t.clear_color_attachment(0, [0.5, 0.25, 0.0, 1.0], [true; 4], None);
        };
        let (tiled, rows) = assert_tiled_matches_untiled(
            64,
            64,
            setup,
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }],
        );
        assert!(rows > 0);
        assert!(!tiled.is_color0_tile_clean(0, 0));
        // Blue over orange: every pixel is the blended destination, not the clear color.
        assert_eq!(pixel(&tiled, 5, 5), [64, 32, 128, 255]);
    }

    #[test]
    fn partial_scissor_clear_invalidates_clean_tiles() {
        let mut t = target(64, 64);
        assert!(t.is_color0_tile_clean(0, 0));
        t.clear_color_attachment(
            0,
            [1.0, 0.0, 0.0, 1.0],
            [true; 4],
            Some(Rect {
                x: 0,
                y: 0,
                w: 16,
                h: 16,
            }),
        );
        assert!(
            !t.is_color0_tile_clean(0, 0),
            "a scissored clear is not a whole-tile value"
        );
        t.clear_color_attachment(0, [0.0, 1.0, 0.0, 1.0], [true; 4], None);
        assert!(t.is_color0_tile_clean(0, 0));
        assert_eq!(t.clear_color0_val(), [0, 255, 0, 255]);

        let prog = varying_program();
        let mut st = state(64, 64);
        st.blend = blend_src_alpha();
        let verts = colored_quad([0.0, 0.0, 1.0, 0.5]);
        let setup = |t: &mut RenderTarget| {
            t.clear_color_attachment(
                0,
                [1.0, 0.0, 0.0, 1.0],
                [true; 4],
                Some(Rect {
                    x: 0,
                    y: 0,
                    w: 16,
                    h: 16,
                }),
            );
        };
        let (tiled, _) = assert_tiled_matches_untiled(
            64,
            64,
            setup,
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }],
        );
        assert_eq!(pixel(&tiled, 5, 60), [128, 0, 128, 255]);
    }

    #[test]
    fn stencil_zfail_marks_stencil_rows_dirty() {
        let prog = untested_program();
        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 0xAB,
            zfail: StencilOp::Replace,
            ..StencilFace::default()
        };
        let mut st = state(32, 32);
        st.depth = depth_state();
        st.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        let verts = colored_quad([1.0, 0.0, 0.0, 1.0]);
        let setup = |t: &mut RenderTarget| {
            t.clear_depth(0.1, true, None);
            t.clear_stencil(0, 0xFF, None);
        };
        let mut t = target(32, 32);
        setup(&mut t);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        // The triangle at depth 0.5 fails LESS, so only the zfail stencil write lands.
        assert_ne!(
            raster.cache.dirty_stencil, 0,
            "a zfail write must mark the stencil row"
        );
        assert_eq!(
            raster.cache.dirty_color, 0,
            "a rejected pixel writes no color"
        );
        assert!(
            raster.store_rows_written > 0,
            "the stencil row must be stored"
        );
        assert_eq!(t.stencil.as_ref().unwrap()[0], 0xAB);
        assert!(t.primary_rgba8().unwrap().iter().all(|&b| b == 0));

        let (reference, _) = render_sequence(
            32,
            32,
            true,
            setup,
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&t, &reference);
    }

    #[test]
    fn untiled_points_invalidate_clean_before_a_tiled_draw() {
        let prog = varying_program();
        let mut point = vertex(0.0, 0.0, 0.0, 1.0);
        point.point_size = 4.0;
        point.varyings[..4].copy_from_slice(&[0.0, 1.0, 0.0, 1.0]);
        let points = [point];
        let tri = colored_quad([0.0, 0.0, 1.0, 0.5]);
        let mut st = state(32, 32);
        st.blend = blend_src_alpha();
        let setup = |t: &mut RenderTarget| {
            t.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
        };

        let mut t = target(32, 32);
        setup(&mut t);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Points,
            &points,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            !t.is_color0_tile_clean(0, 0),
            "an untiled point draw must invalidate the bit"
        );
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &tri,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );

        let (reference, _) = render_sequence(
            32,
            32,
            true,
            setup,
            &[
                TestDraw {
                    mode: PrimitiveMode::Points,
                    verts: &points,
                    prog: &prog,
                    state: &st,
                },
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &tri,
                    prog: &prog,
                    state: &st,
                },
            ],
        );
        assert_identical(&t, &reference);
        // The blend must see the green point pixel as its destination, not the clear black.
        let center = pixel(&t, 15, 15);
        assert_eq!(
            center,
            [0, 128, 128, 255],
            "point pixel did not reach the blend"
        );
    }

    /// Smooth, non-trivial fragment shader: a quad-centre sample is accurate but not exact.
    const FS_SMOOTH: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb * v_color.rgb, 1.0); }
"#;

    fn render_with_vrs(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        vrs: bool,
    ) -> RenderTarget {
        let mut t = target(w, h);
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            st,
            &mut t,
            &mut vm,
        );
        t
    }

    /// Mean absolute RGB-channel error over covered pixels, in 0..=255 units.
    fn covered_mae(a: &RenderTarget, b: &RenderTarget) -> f64 {
        let (pa, pb) = (a.primary_rgba8().unwrap(), b.primary_rgba8().unwrap());
        let (mut sum, mut count) = (0u64, 0u64);
        for (ca, cb) in pa.chunks_exact(4).zip(pb.chunks_exact(4)) {
            if ca[3] == 0 {
                continue;
            }
            for c in 0..3 {
                sum += u64::from(ca[c].abs_diff(cb[c]));
            }
            count += 3;
        }
        if count == 0 {
            0.0
        } else {
            sum as f64 / count as f64
        }
    }

    /// PSNR over the RGB channels, in dB; infinite for a bit-identical pair.
    fn psnr(a: &RenderTarget, b: &RenderTarget) -> f64 {
        let (pa, pb) = (a.primary_rgba8().unwrap(), b.primary_rgba8().unwrap());
        let (mut se, mut n) = (0.0f64, 0u64);
        for (ca, cb) in pa.chunks_exact(4).zip(pb.chunks_exact(4)) {
            for c in 0..3 {
                let d = f64::from(ca[c]) - f64::from(cb[c]);
                se += d * d;
                n += 1;
            }
        }
        if se == 0.0 {
            return f64::INFINITY;
        }
        10.0 * (255.0f64 * 255.0 / (se / n as f64)).log10()
    }

    /// VRS parity gate: per-pixel depth, exact silhouette, and at least `min_psnr` on colour.
    fn assert_vrs_parity(exact: &RenderTarget, vrs: &RenderTarget, min_psnr: f64) {
        assert_eq!(
            exact.depth.as_deref(),
            vrs.depth.as_deref(),
            "VRS depth is not per-pixel"
        );
        let (pe, pv) = (exact.primary_rgba8().unwrap(), vrs.primary_rgba8().unwrap());
        let mut max_diff = 0u8;
        for (ce, cv) in pe.chunks_exact(4).zip(pv.chunks_exact(4)) {
            assert_eq!(ce[3] != 0, cv[3] != 0, "VRS changed the silhouette");
            if ce[3] == 0 {
                assert_eq!(ce, cv, "VRS wrote outside the triangle");
            }
            for c in 0..3 {
                max_diff = max_diff.max(ce[c].abs_diff(cv[c]));
            }
        }
        let p = psnr(exact, vrs);
        println!("VRS parity: {p:.2} dB (max channel diff {max_diff})");
        assert!(
            p >= min_psnr,
            "PSNR {p:.2} dB below the {min_psnr} dB gate (max channel diff {max_diff})"
        );
    }

    /// Renders one triangle draw with an explicit sampler and optional VRS, returning the
    /// target and the number of quad centres the draw queued through VRS.
    fn render_with_sampler(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        vrs: bool,
        samplers: &dyn TextureSampler,
    ) -> (RenderTarget, usize) {
        let mut t = target(w, h);
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            samplers,
            st,
            &mut t,
            &mut vm,
        );
        (t, raster.vrs_quads_pushed)
    }

    /// A 32x32 RGBA8 ramp whose texel values are exactly linear, so bilinear filtering is
    /// globally affine and a quad-centre sample matches the four pixel samples bit for bit.
    fn linear_texture() -> Texture {
        let mut bytes = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32u32 {
            for x in 0..32u32 {
                bytes.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, ((x + y) * 4) as u8, 255]);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            32,
            32,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("texture upload");
        tex
    }

    /// A `size` cube map whose six faces hold the same smooth quadratic gradient.
    fn rgba_cube(size: u32) -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        let d = (size - 1).max(1) as f32;
        for face in 0..6 {
            let mut bytes = Vec::with_capacity((size * size * 4) as usize);
            for y in 0..size {
                for x in 0..size {
                    let fx = x as f32 / d;
                    let fy = y as f32 / d;
                    bytes.extend_from_slice(&[
                        (fx * fx * 255.0) as u8,
                        (fy * fy * 255.0) as u8,
                        ((fx + fy) * 0.5 * 255.0) as u8,
                        255,
                    ]);
                }
            }
            tex.upload_2d(
                face,
                0,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("cube upload");
        }
        tex.generate_mipmaps();
        tex
    }

    /// A `w x h` RGBA8 gradient, optionally with a full mip chain. Red and green are
    /// quadratic ramps, so a 2x2 centre sample differs from the four pixel samples by a
    /// fraction of a byte while the colour stays smooth enough for a tight PSNR gate.
    fn rgba_texture(w: u32, h: u32, mips: bool) -> Texture {
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        let dx = (w - 1).max(1) as f32;
        let dy = (h - 1).max(1) as f32;
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / dx;
                let fy = y as f32 / dy;
                let r = (fx * fx * 255.0) as u8;
                let g = (fy * fy * 255.0) as u8;
                let b = ((fx + fy) * 0.5 * 255.0) as u8;
                bytes.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("texture upload");
        if mips {
            tex.generate_mipmaps();
        }
        tex
    }

    fn smooth_triangle() -> [ClipVertex; 3] {
        [
            varying(-1.0, -1.0, 0.0, 1.0, &[0.4, 0.5, 0.6, 1.0]),
            varying(1.0, -1.0, 0.0, 1.0, &[0.6, 0.5, 0.4, 1.0]),
            varying(-1.0, 1.0, 0.0, 1.0, &[0.5, 0.6, 0.5, 1.0]),
        ]
    }

    fn f32_target(w: u32, h: u32) -> RenderTarget {
        let mut t = target(w, h);
        t.colors[0] = Some(ColorPlane::new_rgba32f(w, h));
        t
    }

    fn f32_plane(t: &RenderTarget) -> &[f32] {
        match t.colors[0].as_ref().expect("color plane") {
            ColorPlane::Rgba32F(v) => v,
            _ => panic!("expected Rgba32F"),
        }
    }

    fn assert_same_f32_target(actual: &RenderTarget, expected: &RenderTarget, label: &str) {
        let (a, b) = (f32_plane(actual), f32_plane(expected));
        assert_eq!(a.len(), b.len(), "{label}: plane length");
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "{label}: lane {i}");
        }
        let depth_bits = |t: &RenderTarget| {
            t.depth
                .as_ref()
                .map(|d| d.iter().map(|z| z.to_bits()).collect::<Vec<_>>())
        };
        assert_eq!(depth_bits(actual), depth_bits(expected), "{label}: depth");
        assert_eq!(actual.stencil, expected.stencil, "{label}: stencil");
    }

    fn draw_f32_target(
        t: &mut RenderTarget,
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        vrs: bool,
        force_vm: bool,
    ) -> (u64, u64, usize) {
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        raster.set_force_vm(force_vm);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            st,
            t,
            &mut vm,
        );
        (
            raster.native_evals,
            raster.f32_fast_flushes,
            raster.vrs_quads_pushed,
        )
    }

    fn colored_fullscreen(z: f32, color: [f32; 4]) -> [ClipVertex; 3] {
        let mut tri = fullscreen(z);
        for v in &mut tri {
            v.varyings[..4].copy_from_slice(&color);
        }
        tri
    }

    /// A recognized micro tape on a float FBO must execute on `NativeFragKernel` and match
    /// the VM bit for bit.
    #[test]
    fn rgba32f_micro_tape_uses_native_kernel_and_matches_vm() {
        let prog = program(VS_VARY, FS_SMOOTH);
        assert!(matches!(
            fast_kernels::recognize(&prog, true),
            Some(NativeFragKernel::Micro(_))
        ));
        let verts = smooth_triangle();
        let mut st = state(32, 32);
        st.depth = depth_state();
        let mut native = f32_target(32, 32);
        let (native_evals, flushes, _) =
            draw_f32_target(&mut native, &prog, &st, &verts, false, false);
        assert!(
            native_evals > 0,
            "Rgba32F draw must execute the native kernel"
        );
        assert!(
            flushes > 0,
            "Rgba32F draw must take the batched float flush"
        );
        let mut vm = f32_target(32, 32);
        let (vm_evals, _, _) = draw_f32_target(&mut vm, &prog, &st, &verts, false, true);
        assert_eq!(vm_evals, 0, "force_vm must bypass the native kernel");
        assert_same_f32_target(&native, &vm, "micro tape native vs VM");
    }

    /// Opaque float draws take the batched quad writer and match the per-pixel path bit for bit,
    /// including partial quads, depth writes, and forced alpha.
    #[test]
    fn rgba32f_opaque_fast_flush_matches_per_pixel_reference() {
        let prog = program(VS_VARY, FS_SMOOTH);
        let (w, h) = (17u32, 13u32);
        let far = colored_fullscreen(0.0, [0.1, 0.9, 0.3, 1.0]);
        let near = colored_fullscreen(-0.5, [0.8, 0.2, 0.4, 1.0]);
        let part = [
            varying(-1.0, -1.0, -0.75, 1.0, &[0.2, 0.4, 0.6, 1.0]),
            varying(0.0, -1.0, -0.75, 1.0, &[0.6, 0.4, 0.2, 0.8]),
            varying(-1.0, 0.0, -0.75, 1.0, &[0.3, 0.7, 0.5, 0.5]),
        ];
        let mut verts = Vec::new();
        verts.extend_from_slice(&far);
        verts.extend_from_slice(&near);
        verts.extend_from_slice(&part);
        for force in [false, true] {
            for write_mask in [false, true] {
                let mut st = state(w, h);
                st.depth = DepthState {
                    test_enabled: true,
                    write_mask,
                    func: CompareFunc::Lequal,
                    ..DepthState::default()
                };
                st.force_opaque_alpha = force;
                let mut fast = f32_target(w, h);
                let (_, flushes, _) = draw_f32_target(&mut fast, &prog, &st, &verts, false, false);
                assert!(flushes > 0, "opaque float draw must use the batched flush");
                let generic = generic_state(st);
                let mut reference = f32_target(w, h);
                draw_f32_target(&mut reference, &prog, &generic, &verts, false, true);
                let label = format!("force={force} write_mask={write_mask}");
                assert_same_f32_target(&fast, &reference, &label);
            }
        }
        let vary_prog = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\n\
             void main() { gl_FragColor = v_color; }",
        );
        let mut st = state(w, h);
        st.depth = depth_state();
        let verts = smooth_triangle();
        let mut fast = f32_target(w, h);
        let (_, flushes, _) = draw_f32_target(&mut fast, &vary_prog, &st, &verts, false, false);
        assert!(
            flushes > 0,
            "trivial varying float draw must use the batched flush"
        );
        let mut reference = f32_target(w, h);
        let generic = generic_state(st);
        draw_f32_target(&mut reference, &vary_prog, &generic, &verts, false, true);
        assert_same_f32_target(&fast, &reference, "trivial varying shader");
    }

    /// Additive float blends load the destination, add the source, and store directly while
    /// staying bit-identical to the per-pixel blend.
    #[test]
    fn rgba32f_additive_fast_flush_matches_per_pixel_reference() {
        let prog = program(VS_VARY, FS_SMOOTH);
        let (w, h) = (17u32, 13u32);
        let make = || {
            let mut t = f32_target(w, h);
            if let Some(ColorPlane::Rgba32F(v)) = t.colors[0].as_mut() {
                for (i, x) in v.iter_mut().enumerate() {
                    *x = ((i % 29) as f32 - 7.0) * 0.25;
                }
            }
            t
        };
        let far = colored_fullscreen(0.0, [0.1, 0.9, 0.3, 1.0]);
        let near = colored_fullscreen(-0.5, [0.8, 0.2, 0.4, 1.0]);
        let part = [
            varying(-1.0, -1.0, -0.75, 1.0, &[0.2, 0.4, 0.6, 1.0]),
            varying(0.0, -1.0, -0.75, 1.0, &[0.6, 0.4, 0.2, 0.8]),
            varying(-1.0, 0.0, -0.75, 1.0, &[0.3, 0.7, 0.5, 0.5]),
        ];
        let mut verts = Vec::new();
        verts.extend_from_slice(&far);
        verts.extend_from_slice(&near);
        verts.extend_from_slice(&part);
        for force in [false, true] {
            for write_mask in [false, true] {
                let mut st = state(w, h);
                st.depth = DepthState {
                    test_enabled: true,
                    write_mask,
                    func: CompareFunc::Lequal,
                    ..DepthState::default()
                };
                st.blend = one_one_blend();
                st.force_opaque_alpha = force;
                let mut fast = make();
                let (_, flushes, _) = draw_f32_target(&mut fast, &prog, &st, &verts, false, false);
                assert!(
                    flushes > 0,
                    "additive float draw must use the batched flush"
                );
                let generic = generic_state(st);
                let mut reference = make();
                draw_f32_target(&mut reference, &prog, &generic, &verts, false, true);
                let label = format!("force={force} write_mask={write_mask}");
                assert_same_f32_target(&fast, &reference, &label);
            }
        }
    }

    /// Untested float draws (opaque and additive, overlapping triangles) take the strip
    /// walk and stay bit-identical to the generic path in draw order, with and without VRS.
    #[test]
    fn rgba32f_untested_overlapping_additive_matches_generic() {
        let prog = program(VS_VARY, FS_SMOOTH);
        let (w, h) = (37u32, 29u32);
        let make = || {
            let mut t = RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false)
                .expect("f32 target");
            if let Some(ColorPlane::Rgba32F(v)) = t.colors[0].as_mut() {
                for (i, x) in v.iter_mut().enumerate() {
                    *x = ((i % 17) as f32 - 5.0) * 0.125;
                }
            }
            t
        };
        let tris: [[(f32, f32, [f32; 4]); 3]; 3] = [
            [
                (-1.0, -1.0, [0.5, 0.25, 0.75, 1.0]),
                (0.8, -0.4, [0.2, 0.6, 0.3, 1.0]),
                (-0.2, 1.0, [0.4, 0.4, 0.8, 1.0]),
            ],
            [
                (-0.8, 0.9, [0.6, 0.2, 0.1, 1.0]),
                (0.9, 0.5, [0.1, 0.8, 0.4, 1.0]),
                (0.3, -0.9, [0.7, 0.3, 0.6, 1.0]),
            ],
            [
                (-0.9, -0.6, [0.3, 0.9, 0.2, 1.0]),
                (0.7, 0.8, [0.8, 0.5, 0.1, 1.0]),
                (0.6, -0.8, [0.2, 0.2, 0.9, 1.0]),
            ],
        ];
        let mut verts = Vec::new();
        for tri in tris {
            for (x, y, c) in tri {
                verts.push(varying(x, y, 0.0, 1.0, &c));
            }
        }
        for (label, blend) in [
            ("additive", one_one_blend()),
            ("opaque", BlendState::default()),
        ] {
            let mut st = state(w, h);
            st.blend = blend;
            for vrs in [false, true] {
                let mut fast = make();
                let mut raster = Rasterizer::new();
                raster.set_vrs_2x2(vrs);
                let mut vm = ShaderVm::new();
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &NullSampler,
                    &st,
                    &mut fast,
                    &mut vm,
                );
                assert!(
                    raster.f32_fast_flushes > 0,
                    "{label} vrs={vrs}: fast float flush"
                );
                let mut reference = make();
                let mut ref_raster = Rasterizer::new();
                ref_raster.set_vrs_2x2(vrs);
                let ref_st = if vrs {
                    ref_raster.force_vrs_generic = true;
                    st
                } else {
                    generic_state(st)
                };
                let mut ref_vm = ShaderVm::new();
                ref_raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &NullSampler,
                    &ref_st,
                    &mut reference,
                    &mut ref_vm,
                );
                assert_same_f32_target(&fast, &reference, &format!("{label} vrs={vrs}"));
            }
        }
    }

    /// 2x2 VRS runs on float targets for opaque and additive draws: per-pixel depth and
    /// silhouette stay exact while colour only drifts to the quad-centre sample.
    #[test]
    fn rgba32f_vrs_matches_exact_for_opaque_and_additive() {
        let prog = program(VS_VARY, FS_SMOOTH);
        assert!(prog.fs.reflection.trivial.is_none());
        let verts = smooth_triangle();
        let (w, h) = (48u32, 48u32);
        let mut st = state(w, h);
        st.depth = depth_state();
        for additive in [false, true] {
            let mut state = st;
            if additive {
                state.blend = one_one_blend();
            }
            let make = || {
                let mut t = f32_target(w, h);
                if additive {
                    if let Some(ColorPlane::Rgba32F(v)) = t.colors[0].as_mut() {
                        for px in v.chunks_exact_mut(4) {
                            px.copy_from_slice(&[0.1, 0.2, 0.3, 0.4]);
                        }
                    }
                }
                t
            };
            let mut exact = make();
            let (_, _, exact_pushed) =
                draw_f32_target(&mut exact, &prog, &state, &verts, false, false);
            assert_eq!(exact_pushed, 0);
            let mut vrs = make();
            let (_, flushes, pushed) =
                draw_f32_target(&mut vrs, &prog, &state, &verts, true, false);
            assert!(pushed > 0, "Rgba32F VRS must queue quad centres");
            assert!(flushes > 0, "Rgba32F VRS must take the float flush");
            let depth_bits = |t: &RenderTarget| {
                t.depth
                    .as_ref()
                    .map(|d| d.iter().map(|z| z.to_bits()).collect::<Vec<_>>())
            };
            assert_eq!(
                depth_bits(&exact),
                depth_bits(&vrs),
                "VRS depth is not per-pixel"
            );
            let (ef, vf) = (f32_plane(&exact), f32_plane(&vrs));
            let floor = if additive { 0.4 } else { 0.0 };
            let mut max_diff = 0.0f32;
            for (idx, (ep, vp)) in ef.chunks_exact(4).zip(vf.chunks_exact(4)).enumerate() {
                let covered = ep[3] > floor;
                assert_eq!(covered, vp[3] > floor, "VRS changed silhouette at {idx}");
                if !covered {
                    let eb: [u32; 4] = core::array::from_fn(|c| ep[c].to_bits());
                    let vb: [u32; 4] = core::array::from_fn(|c| vp[c].to_bits());
                    assert_eq!(eb, vb, "VRS wrote outside at {idx}");
                    continue;
                }
                for c in 0..4 {
                    max_diff = max_diff.max((ep[c] - vp[c]).abs());
                }
            }
            assert!(
                max_diff < 0.05,
                "VRS colour drift {max_diff} too high (additive={additive})"
            );
        }
    }

    /// A smooth lit triangle takes the 2x2 rate reduction: tiny colour error, native-resolution
    /// silhouette and per-pixel depth. This also proves VRS activates in this harness.
    #[test]
    fn vrs_2x2_activates_on_smooth_lit_triangle() {
        let prog = program(VS_VARY, FS_SMOOTH);
        assert!(prog.fs.reflection.trivial.is_none(), "must use the VM path");
        assert!(!prog.fs.reflection.needs_quad_neighbours);
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = smooth_triangle();
        let exact = render_with_vrs(&prog, &st, &verts, 64, 64, false);
        let vrs = render_with_vrs(&prog, &st, &verts, 64, 64, true);

        let mae = covered_mae(&exact, &vrs);
        assert!(mae > 0.0, "VRS must actually shade quad centres");
        assert!(
            mae < 1.0,
            "smooth VRS colour error must stay under one byte: {mae}"
        );
        // Native-resolution depth writes must stay bit-identical to the per-pixel path.
        assert_eq!(
            exact.depth.as_deref(),
            vrs.depth.as_deref(),
            "VRS depth is not per-pixel"
        );
        // Coverage is native-resolution: the silhouette is exactly the exact path's.
        let (pe, pv) = (exact.primary_rgba8().unwrap(), vrs.primary_rgba8().unwrap());
        for (ce, cv) in pe.chunks_exact(4).zip(pv.chunks_exact(4)) {
            assert_eq!(ce[3] != 0, cv[3] != 0, "VRS changed the silhouette");
            if ce[3] == 0 {
                assert_eq!(ce, cv, "VRS wrote outside the triangle");
            }
        }
    }

    /// Curved specular meshes with narrow triangles must flush staged VRS lanes before overlap
    /// flushes and sample partial quads inside the triangle rather than extrapolating outside.
    #[test]
    fn vrs_2x2_curved_specular_mesh_avoids_stale_and_extrapolated_speckles() {
        const VS_SPEC: &str = r#"
precision highp float;
attribute vec3 a_pos;
attribute vec3 a_norm;
varying vec3 v_norm;
void main() {
    v_norm = a_norm;
    gl_Position = vec4(a_pos, 1.0);
}
"#;
        const FS_SPEC: &str = r#"
precision highp float;
varying vec3 v_norm;
void main() {
    vec3 n = normalize(v_norm);
    vec3 l = normalize(vec3(0.4, 0.6, 0.7));
    vec3 h = normalize(l + vec3(0.0, 0.0, 1.0));
    float diff = max(dot(n, l), 0.0);
    float spec = pow(max(dot(n, h), 0.0), 64.0);
    vec3 c = vec3(0.18) + vec3(0.55) * diff + vec3(0.95) * spec;
    gl_FragColor = vec4(clamp(c, 0.0, 1.0), 1.0);
}
"#;
        let prog = program(VS_SPEC, FS_SPEC);
        let mut st = state(128, 128);
        st.depth = depth_state();

        // Thin curved spout-like tube (32 rings x 12 sides) producing dense narrow triangles.
        let (rings, sides) = (32usize, 12usize);
        let mut verts = Vec::with_capacity(rings * sides * 6);
        let push_v = |verts: &mut Vec<ClipVertex>, u: usize, v: usize| {
            let tu = u as f32 / rings as f32;
            let phi = (v % sides) as f32 * std::f32::consts::TAU / sides as f32;
            let cx = -0.75 + tu * 1.5;
            let cy = (tu * std::f32::consts::PI).sin() * 0.35;
            let r = 0.14 - tu * 0.05;
            let nx = phi.cos() * 0.25;
            let ny = phi.sin();
            let nz = phi.cos() * 0.968;
            let x = cx + nx * r;
            let y = cy + ny * r;
            let z = 0.2 - nz * r;
            let mut varyings = [0.0f32; MAX_VARYING_SLOTS];
            varyings[0] = nx;
            varyings[1] = ny;
            varyings[2] = nz;
            verts.push(ClipVertex {
                clip: [x, y, z, 1.0],
                point_size: 1.0,
                varyings,
            });
        };
        for u in 0..rings {
            for v in 0..sides {
                push_v(&mut verts, u, v);
                push_v(&mut verts, u + 1, v);
                push_v(&mut verts, u + 1, v + 1);
                push_v(&mut verts, u, v);
                push_v(&mut verts, u + 1, v + 1);
                push_v(&mut verts, u, v + 1);
            }
        }

        let exact = render_with_vrs(&prog, &st, &verts, 128, 128, false);
        let vrs = render_with_vrs(&prog, &st, &verts, 128, 128, true);
        let (pe, pv) = (exact.primary_rgba8().unwrap(), vrs.primary_rgba8().unwrap());
        let luma = |buf: &[u8], x: usize, y: usize| -> i32 {
            let o = (y * 128 + x) * 4;
            (buf[o] as i32 + buf[o + 1] as i32 + buf[o + 2] as i32) / 3
        };
        let mut max_overshoot = 0i32;
        let mut speckles = 0usize;
        for y in 0..128usize {
            for x in 0..128usize {
                let o = (y * 128 + x) * 4;
                assert_eq!(
                    pe[o + 3],
                    pv[o + 3],
                    "VRS must preserve native silhouette coverage"
                );
                if pe[o + 3] == 0 {
                    continue;
                }
                let lv = luma(pv, x, y);
                let mut lo = i32::MAX;
                let mut hi = i32::MIN;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let nx = (x as i32 + dx).clamp(0, 127) as usize;
                        let ny = (y as i32 + dy).clamp(0, 127) as usize;
                        if pe[(ny * 128 + nx) * 4 + 3] != 0 {
                            let l = luma(pe, nx, ny);
                            lo = lo.min(l);
                            hi = hi.max(l);
                        }
                    }
                }
                let over = (lv - hi).max(lo - lv).max(0);
                max_overshoot = max_overshoot.max(over);
                if over > 12 {
                    speckles += 1;
                }
            }
        }
        assert!(
            speckles == 0,
            "VRS produced {speckles} out-of-neighborhood speckles >12/255 (max_overshoot={max_overshoot})"
        );
    }

    /// Discard and `gl_FragCoord` shaders keep the per-pixel path, so their output is
    /// bit-identical with VRS enabled: a quad-centre sample would move a cut edge or a
    /// screen-space coordinate by a whole quad.
    #[test]
    fn vrs_2x2_skips_discard_and_frag_coord_shaders() {
        let mut st = state(64, 64);
        st.depth = depth_state();

        const FS_DISCARD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { if (v_color.r < 0.5) discard; gl_FragColor = v_color; }
"#;
        let discard = program(VS_VARY, FS_DISCARD);
        assert!(discard.fs.reflection.uses_discard);
        let verts = smooth_triangle();
        let exact = render_with_vrs(&discard, &st, &verts, 64, 64, false);
        let vrs = render_with_vrs(&discard, &st, &verts, 64, 64, true);
        assert_identical(&exact, &vrs);

        const FS_COORD: &str = r#"
precision highp float;
void main() {
    gl_FragColor = vec4(fract(gl_FragCoord.x / 8.0), fract(gl_FragCoord.y / 8.0), 0.0, 1.0);
}
"#;
        let coord = program(VS_BASIC, FS_COORD);
        assert_ne!(coord.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
        let verts = smooth_triangle();
        let exact = render_with_vrs(&coord, &st, &verts, 64, 64, false);
        let vrs = render_with_vrs(&coord, &st, &verts, 64, 64, true);
        assert_identical(&exact, &vrs);
    }

    /// A non-mipmapped textured quad keeps the tight 16-independent-quad packing: with no
    /// mip chain the sampler never reads lane derivatives, so a quad-centre sample is exact
    /// up to the texture filter's own curvature.
    #[test]
    fn vrs_2x2_activates_on_a_non_mipmapped_textured_quad() {
        const FS_TEX: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 1.0); }
"#;
        let prog = program(VS_UV, FS_TEX);
        assert!(prog.fs.reflection.trivial.is_none(), "must use the VM path");
        assert!(
            prog.fs.reflection.needs_quad_neighbours,
            "texture2D reads lanes"
        );
        assert!(!prog.fs.uses_explicit_derivatives());
        let tex = linear_texture();
        let mut bound = BoundSamplers::new();
        let sampler = SamplerState {
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        assert!(bound.bind(0, &tex, sampler));
        assert!(!bound.any_mip_or_dual_filter(), "no mip and equal filters");
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = uv_quad();
        let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
        let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
        assert!(pushed > 0, "VRS must queue quad centres");
        assert_vrs_parity(&exact, &vrs, 34.0);
    }

    /// A mipmapped textured quad takes the 4x4 super-quad packing, whose 2-pixel lane spacing
    /// is corrected by the coarse LOD bias, so it selects the same mip level as the per-pixel
    /// path and stays inside the parity gate.
    #[test]
    fn vrs_2x2_coarse_lod_matches_the_exact_mipmapped_quad() {
        const FS_TEX: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 1.0); }
"#;
        let prog = program(VS_UV, FS_TEX);
        assert!(!prog.fs.uses_explicit_derivatives());
        let tex = rgba_texture(128, 128, true);
        let mut bound = BoundSamplers::new();
        let sampler = SamplerState {
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        assert!(bound.bind(0, &tex, sampler));
        assert!(
            bound.any_mip_or_dual_filter(),
            "a mip chain needs the coarse packing"
        );
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = uv_quad();
        let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
        let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
        assert!(pushed >= 4, "a coarse batch must push whole super-quads");
        assert_vrs_parity(&exact, &vrs, 34.0);
    }

    /// A mipmapped `textureCube` quad also takes the coarse packing and stays inside the
    /// parity gate, proving the cube LOD bias on the raster path.
    #[test]
    fn vrs_2x2_coarse_lod_matches_the_exact_cubemap_quad() {
        const FS: &str = r#"
precision highp float;
uniform samplerCube u_cube;
varying vec2 v_uv;
void main() {
    vec3 d = vec3(v_uv * 2.0 - 1.0, 1.0);
    gl_FragColor = vec4(textureCube(u_cube, d).rgb * 0.75, 1.0);
}
"#;
        let prog = program(VS_UV, FS);
        assert!(
            prog.fs.reflection.needs_quad_neighbours,
            "textureCube reads lanes"
        );
        assert!(!prog.fs.uses_explicit_derivatives());
        let tex = rgba_cube(32);
        let mut bound = BoundSamplers::new();
        let sampler = SamplerState {
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        assert!(bound.bind(0, &tex, sampler));
        assert!(
            bound.any_mip_or_dual_filter(),
            "a cube mip chain needs the coarse packing"
        );
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = uv_quad();
        let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
        let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
        assert!(pushed >= 4, "a coarse batch must push whole super-quads");
        assert_vrs_parity(&exact, &vrs, 34.0);
    }

    /// A `SRC_ALPHA` blend draw takes VRS: the shaded centre is blended with the same 4-wide
    /// formula as the per-pixel flush, so only the centre sample differs.
    #[test]
    fn vrs_2x2_activates_on_a_src_alpha_blended_quad() {
        const FS_ALPHA: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb * v_color.rgb, 0.5); }
"#;
        let prog = program(VS_VARY, FS_ALPHA);
        assert!(prog.fs.reflection.trivial.is_none());
        let mut st = state(64, 64);
        st.depth = depth_state();
        st.blend = blend_src_alpha();
        assert!(
            matches!(
                blend_fast_kind(&st, true, 1, true),
                BlendFastKind::SrcAlpha { .. }
            ),
            "the draw must reach the fast blend family"
        );
        let verts = smooth_triangle();
        let exact = render_with_vrs(&prog, &st, &verts, 64, 64, false);
        let vrs = render_with_vrs(&prog, &st, &verts, 64, 64, true);
        assert!(
            covered_mae(&exact, &vrs) > 0.0,
            "VRS must shade quad centres"
        );
        assert_vrs_parity(&exact, &vrs, 34.0);
    }

    /// The AoS VRS blend must match the per-pixel blend bit for bit for every fast-blend
    /// family, including partial quads and forced alpha.
    #[test]
    fn vrs_2x2_fast_blend_matches_per_pixel_exactly() {
        let prog = alpha_program(false);
        let color = [0.8, 0.1, 0.2, 0.5];
        let verts = [
            varying(-1.0, -1.0, -0.25, 1.0, &color),
            varying(1.0, -1.0, -0.25, 1.0, &color),
            varying(-1.0, 1.0, -0.25, 1.0, &color),
        ];
        let blends = [
            src_alpha_blend(false),
            src_alpha_blend(true),
            premult_blend(),
            one_one_blend(),
            src_alpha_one_blend(SrcAlphaOneAlpha::SrcAlpha),
            src_alpha_one_blend(SrcAlphaOneAlpha::One),
            src_alpha_one_blend(SrcAlphaOneAlpha::Keep),
            multiply_blend(),
            min_blend(),
            max_blend(),
            src_alpha_keep_alpha_blend(),
            src_alpha_alpha_reverse_blend(),
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::One,
                eq_rgb: BlendEquation::Subtract,
                eq_alpha: BlendEquation::Add,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::One,
                eq_rgb: BlendEquation::ReverseSubtract,
                eq_alpha: BlendEquation::Add,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::ConstantAlpha,
                dst_rgb: BlendFactor::OneMinusConstantAlpha,
                src_alpha: BlendFactor::ConstantAlpha,
                dst_alpha: BlendFactor::OneMinusConstantAlpha,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::Add,
                constant_color: [0.65, 0.35, 0.85, 0.55],
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::SrcColor,
                dst_rgb: BlendFactor::OneMinusSrcColor,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::OneMinusSrcAlpha,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::Subtract,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::ConstantColor,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::OneMinusConstantAlpha,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::ReverseSubtract,
                constant_color: [0.3, 0.7, 0.5, 0.4],
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::OneMinusSrcColor,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::OneMinusSrcColor,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::Add,
                ..BlendState::default()
            },
        ];
        for blend in blends {
            for force in [false, true] {
                let mut st = state(32, 32);
                st.depth = depth_state();
                st.blend = blend;
                st.force_opaque_alpha = force;
                assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
                let exact = render_with_sampler(&prog, &st, &verts, 32, 32, false, &NullSampler).0;
                let (vrs, pushed) =
                    render_with_sampler(&prog, &st, &verts, 32, 32, true, &NullSampler);
                assert!(pushed > 0, "the draw must queue VRS quad centres");
                assert_identical(&exact, &vrs);
            }
        }
    }

    /// The opaque VRS flush packs a slot's four centres at once and must stay bit-identical
    /// to the per-pixel path for a constant-colour triangle.
    #[test]
    fn vrs_2x2_opaque_constant_color_matches_per_pixel_exactly() {
        let prog = alpha_program(false);
        let color = [0.8, 0.1, 0.2, 1.0];
        let verts = [
            varying(-1.0, -1.0, -0.25, 1.0, &color),
            varying(1.0, -1.0, -0.25, 1.0, &color),
            varying(-1.0, 1.0, -0.25, 1.0, &color),
        ];
        let mut st = state(32, 32);
        st.depth = depth_state();
        let exact = render_with_sampler(&prog, &st, &verts, 32, 32, false, &NullSampler).0;
        let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 32, 32, true, &NullSampler);
        assert!(pushed > 0, "the draw must queue VRS quad centres");
        assert_identical(&exact, &vrs);
    }

    /// Overlapping translucent depth-tested quads must blend in draw order through the
    /// early-Z fast-blend walk, matching the generic per-pixel path exactly.
    #[test]
    fn blend_zless_overlapping_translucent_quads_match_generic() {
        let (w, h) = (64u32, 64u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let prog = alpha_program(false);
        let quads = [
            ((2, 2, 40, 38), -0.6, [0.9, 0.2, 0.1, 0.6]),
            ((10, 6, 52, 44), -0.3, [0.1, 0.8, 0.2, 0.5]),
            ((20, 12, 60, 50), 0.0, [0.2, 0.3, 0.9, 0.7]),
            ((6, 20, 46, 58), 0.3, [0.8, 0.7, 0.1, 0.4]),
            ((24, 4, 58, 40), -0.1, [0.3, 0.9, 0.8, 0.6]),
            ((4, 10, 50, 56), 0.2, [0.9, 0.9, 0.9, 0.35]),
        ];
        let mut verts = Vec::new();
        for (rect, z, color) in quads {
            verts.extend_from_slice(&translucent_quad(w, h, rect, z, color));
        }
        for write_mask in [false, true] {
            for func in [CompareFunc::Less, CompareFunc::Lequal] {
                let mut st = state(w, h);
                st.depth = DepthState {
                    test_enabled: true,
                    write_mask,
                    func,
                    ..DepthState::default()
                };
                st.blend = src_alpha_blend(false);
                assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
                let generic = generic_state(st);
                assert_eq!(
                    blend_fast_kind(&generic, true, 1, true),
                    BlendFastKind::None
                );
                let fast = render_blended(&prog, &st, &verts, w, h, clear);
                let reference = render_blended(&prog, &generic, &verts, w, h, clear);
                assert_identical(&fast, &reference);
            }
        }
    }

    /// An explicit `dFdx`/`dFdy` shader takes the 4x4 super-quad packing, whose two-pixel
    /// lane spacing the half derivative scale corrects, so the normal-map shape keeps the
    /// rate reduction instead of falling back to the per-pixel path.
    #[test]
    fn vrs_2x2_activates_on_explicit_derivative_shaders() {
        const FS_DERIV: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec2 d = dFdx(v_uv) + dFdy(v_uv);
    gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb + d.x, 1.0);
}
"#;
        let prog = program(VS_UV, FS_DERIV);
        assert!(prog.fs.uses_explicit_derivatives(), "dFdx must be detected");
        assert!(prog.fs.reflection.needs_quad_neighbours);
        let tex = rgba_texture(64, 64, true);
        let mut bound = BoundSamplers::new();
        let sampler = SamplerState {
            mip_filter: MipFilterMode::Linear,
            ..SamplerState::default()
        };
        assert!(bound.bind(0, &tex, sampler));
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = uv_quad();
        let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
        let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
        assert!(
            pushed >= 4,
            "a derivative draw must push whole coarse super-quads"
        );
        assert_vrs_parity(&exact, &vrs, 40.0);
    }

    /// A mipmapped textured program plus its texture: the coarse packing, a VM shader, and
    /// the opaque depth path, which is the shape both VRS tests below need.
    fn vrs_coarse_scene(w: u32, h: u32) -> (CompiledProgram, Texture, DrawState) {
        const FS_TEX: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 1.0); }
"#;
        let prog = program(VS_UV, FS_TEX);
        assert!(prog.fs.reflection.trivial.is_none(), "must use the VM path");
        let tex = rgba_texture(128, 128, true);
        let mut st = state(w, h);
        st.depth = depth_state();
        (prog, tex, st)
    }

    /// Binds the coarse scene's mipmapped texture to unit 0 and proves it selects the
    /// 4x4 super-quad packing.
    fn coarse_samplers(tex: &Texture) -> BoundSamplers<'_> {
        let mut bound = BoundSamplers::new();
        let sampler = SamplerState {
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        assert!(bound.bind(0, tex, sampler));
        assert!(
            bound.any_mip_or_dual_filter(),
            "a mip chain needs the coarse packing"
        );
        bound
    }

    /// An axis-aligned `size`-pixel quad whose top-left pixel is `(x0, y0)` at clip depth `z`.
    fn span_quad(verts: &mut Vec<ClipVertex>, x0: f32, y0: f32, size: f32, z: f32, w: u32, h: u32) {
        let corner = |x: f32, y: f32| {
            let u = (x - clip_sx(x0, w)) / (clip_sx(x0 + size, w) - clip_sx(x0, w));
            let v = (y - clip_sy(y0, h)) / (clip_sy(y0 + size, h) - clip_sy(y0, h));
            varying(x, y, z, 1.0, &[u, v])
        };
        let (xa, xb) = (clip_sx(x0, w), clip_sx(x0 + size, w));
        let (ya, yb) = (clip_sy(y0, h), clip_sy(y0 + size, h));
        verts.extend_from_slice(&[
            corner(xa, yb),
            corner(xb, yb),
            corner(xb, ya),
            corner(xa, yb),
            corner(xb, ya),
            corner(xa, ya),
        ]);
    }

    /// The 8x8 bound rejects a fully occluded coarse-VRS draw before any super-quad walk:
    /// the back draw pushes no quad centres and the framebuffer stays bit-identical.
    #[test]
    fn vrs_coarse_hiz_rejects_a_fully_occluded_draw() {
        let (prog, tex, st) = vrs_coarse_scene(64, 64);
        let bound = coarse_samplers(&tex);
        // Three coincident quads keep every tile's bin above the four-triangle Hi-Z threshold.
        let quads = |z: f32| {
            let mut v = Vec::new();
            for _ in 0..3 {
                span_quad(&mut v, 0.0, 0.0, 64.0, z, 64, 64);
            }
            v
        };
        let front = quads(-0.6); // window depth 0.2
        let back = quads(0.6); // window depth 0.8
        let render = |vrs: bool| -> (RenderTarget, usize, usize, usize, usize) {
            let mut t = target(64, 64);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &front,
                &prog,
                &[],
                &bound,
                &st,
                &mut t,
                &mut vm,
            );
            raster.set_vrs_2x2(vrs);
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &back,
                &prog,
                &[],
                &bound,
                &st,
                &mut t,
                &mut vm,
            );
            (
                t,
                raster.vrs_quads_pushed,
                raster.vrs_sub_quads,
                raster.cache.hiz_skips,
                raster.hiz_tiles_skipped,
            )
        };
        let (exact, exact_pushed, _, _, _) = render(false);
        let (vrs, pushed, subs, skips, tiles_skipped) = render(true);
        assert_eq!(
            pushed, 0,
            "the 8x8 bound must reject every super-quad of the occluded draw"
        );
        assert_eq!(exact_pushed, 0, "the per-quad path must reject it too");
        assert_eq!(
            subs, 0,
            "a rejected block must cost no sub-quad edge or depth work"
        );
        // The persisted whole-tile bound may reject the draw before the per-block walk.
        assert!(
            skips > 0 || tiles_skipped > 0,
            "the reject must come from the 8x8 bound, not an empty bin"
        );
        assert_identical(&exact, &vrs);

        // Negative control: the same coarse draw in front of the bound cannot be rejected,
        // so it must walk and push its super-quads. Without the bound the count is not zero.
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &front,
            &prog,
            &[],
            &bound,
            &st,
            &mut t,
            &mut vm,
        );
        raster.set_vrs_2x2(true);
        let near = quads(-0.9); // window depth 0.05, in front of the stored 0.2
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &near,
            &prog,
            &[],
            &bound,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.vrs_quads_pushed > 0,
            "a nearer draw must walk its super-quads"
        );
        assert!(
            raster.vrs_sub_quads > 0,
            "a nearer draw must evaluate sub-quads"
        );
    }

    /// A tile that mixes 5x5 triangles with large ones switches packing between them without
    /// dropping the batch: the small ones stay per-quad, the large ones stay coarse, and the
    /// frame keeps VRS parity. The 24x24 quad leaves a partial super-quad group queued, so a
    /// missing flush on the next mode switch would punch a visible hole.
    #[test]
    fn vrs_coarse_mixes_small_and_large_triangles_in_one_tile() {
        let (prog, tex, st) = vrs_coarse_scene(32, 32);
        let bound = coarse_samplers(&tex);
        let mut verts = Vec::new();
        // A 4x-screen quad covers the whole 32x32 tile with both triangles, so the coarse
        // walk takes the provably interior branch and leaves no partial group queued.
        let mut big = Vec::new();
        span_quad(&mut big, -32.0, -32.0, 96.0, 0.5, 32, 32);
        verts.extend_from_slice(&big);
        span_quad(&mut verts, 2.0, 2.0, 5.0, -0.5, 32, 32);
        // A 24x24 box holding a 2-pixel sliver: the coarse walk pushes exactly one group, so
        // four super-quad centres are still queued when the next small triangle arrives.
        let (sx0, sy0) = (clip_sx(2.0, 32), clip_sy(2.0, 32));
        let (sx1, sy1) = (clip_sx(26.0, 32), clip_sy(26.2, 32));
        verts.extend_from_slice(&[
            varying(sx0, sy0, 0.4, 1.0, &[0.0, 0.0]),
            varying(sx1, sy0, 0.4, 1.0, &[1.0, 0.0]),
            varying(sx0, sy1, 0.4, 1.0, &[0.0, 1.0]),
        ]);
        span_quad(&mut verts, 9.0, 2.0, 5.0, -0.5, 32, 32);
        span_quad(&mut verts, 16.0, 2.0, 5.0, -0.5, 32, 32);
        span_quad(&mut verts, 23.0, 2.0, 5.0, -0.5, 32, 32);
        let render = |vrs: bool| -> (RenderTarget, usize) {
            let mut t = target(32, 32);
            let mut raster = Rasterizer::new();
            raster.set_vrs_2x2(vrs);
            // Keep the caller's order so a large triangle is followed by a small one, which
            // is the transition that must flush the queued super-quad group.
            raster.set_front_to_back_sort(false);
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &[],
                &bound,
                &st,
                &mut t,
                &mut vm,
            );
            (t, raster.vrs_quads_pushed)
        };
        let (exact, exact_pushed) = render(false);
        let (vrs, pushed) = render(true);
        assert_eq!(exact_pushed, 0, "the per-quad path pushes no VRS centres");
        assert!(
            pushed >= 4,
            "the large triangles must still take the coarse walk"
        );
        assert_vrs_parity(&exact, &vrs, 34.0);
    }

    /// Throughput probe for the mipmapped textured + `SRC_ALPHA` blend shape: exact versus
    /// balanced on a 512x512 full-screen quad. Ignored by default because it is a timing run.
    #[test]
    #[ignore = "throughput measurement; run with --ignored --nocapture"]
    fn vrs_textured_blend_throughput() {
        use std::time::Instant;
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 0.5); }
"#;
        const FS_HEAVY: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec3 c = texture2D(u_tex, v_uv).rgb;
    float x = v_uv.x + c.r;
    x = sin(x * 1.13 + 0.01); x = sin(x * 1.13 + 0.02);
    x = sin(x * 1.13 + 0.03); x = sin(x * 1.13 + 0.04);
    x = sin(x * 1.13 + 0.05); x = sin(x * 1.13 + 0.06);
    x = sin(x * 1.13 + 0.07); x = sin(x * 1.13 + 0.08);
    x = sin(x * 1.13 + 0.09); x = sin(x * 1.13 + 0.10);
    x = sin(x * 1.13 + 0.11); x = sin(x * 1.13 + 0.12);
    x = sin(x * 1.13 + 0.13); x = sin(x * 1.13 + 0.14);
    x = sin(x * 1.13 + 0.15); x = sin(x * 1.13 + 0.16);
    x = sin(x * 1.13 + 0.17); x = sin(x * 1.13 + 0.18);
    x = sin(x * 1.13 + 0.19); x = sin(x * 1.13 + 0.20);
    x = sin(x * 1.13 + 0.21); x = sin(x * 1.13 + 0.22);
    x = sin(x * 1.13 + 0.23); x = sin(x * 1.13 + 0.24);
    x = sin(x * 1.13 + 0.25); x = sin(x * 1.13 + 0.26);
    x = sin(x * 1.13 + 0.27); x = sin(x * 1.13 + 0.28);
    x = sin(x * 1.13 + 0.29); x = sin(x * 1.13 + 0.30);
    x = sin(x * 1.13 + 0.31); x = sin(x * 1.13 + 0.32);
    gl_FragColor = vec4(c * (0.5 + 0.5 * x), 0.5);
}
"#;
        let tex = rgba_texture(256, 256, true);
        let mut bound = BoundSamplers::new();
        let sampler = SamplerState {
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        assert!(bound.bind(0, &tex, sampler));
        let mut st = state(512, 512);
        st.depth = depth_state();
        st.blend = blend_src_alpha();
        let verts = uv_quad();
        let frames = 10;
        let time = |src: &str, vrs: bool| -> (f64, [u8; 4]) {
            let prog = program(VS_UV, src);
            let mut t = target(512, 512);
            let mut raster = Rasterizer::new();
            raster.set_vrs_2x2(vrs);
            let mut vm = ShaderVm::new();
            for _ in 0..2 {
                t.clear_depth(1.0, true, None);
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &bound,
                    &st,
                    &mut t,
                    &mut vm,
                );
            }
            let start = Instant::now();
            for _ in 0..frames {
                t.clear_depth(1.0, true, None);
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &bound,
                    &st,
                    &mut t,
                    &mut vm,
                );
            }
            (
                start.elapsed().as_secs_f64() * 1000.0 / frames as f64,
                pixel(&t, 256, 256),
            )
        };
        for (name, src) in [("1-tap", FS), ("32-sin", FS_HEAVY)] {
            let (exact, ep) = time(src, false);
            let (balanced, bp) = time(src, true);
            println!(
                "512x512 mipmapped textured SrcAlpha {name}: exact {exact:.2} ms/frame, \
                 balanced {balanced:.2} ms/frame, speedup {:.2}x (centre {ep:?} vs {bp:?})",
                exact / balanced
            );
        }
    }

    /// Renders one triangle draw, optionally forcing the VM to shade the reference.
    fn render_program(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        force_vm: bool,
    ) -> RenderTarget {
        let mut t = target(w, h);
        let mut raster = Rasterizer::new();
        raster.set_force_vm(force_vm);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            st,
            &mut t,
            &mut vm,
        );
        t
    }

    fn depth_color_quad() -> [ClipVertex; 6] {
        [
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(1.0, -1.0, -0.5, 1.0, &[0.0, 1.0, 0.0, 1.0]),
            varying(1.0, 1.0, 0.5, 1.0, &[0.0, 0.0, 1.0, 1.0]),
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(1.0, 1.0, 0.5, 1.0, &[0.0, 0.0, 1.0, 1.0]),
            varying(-1.0, 1.0, 0.5, 1.0, &[1.0, 1.0, 0.0, 1.0]),
        ]
    }

    #[test]
    fn native_varying_color_opaque_is_bit_identical_to_the_vm() {
        let prog = varying_program();
        assert!(matches!(
            prog.fs.reflection.trivial,
            Some(TrivialFragment::VaryingColor { .. })
        ));
        let mut st = state(96, 96);
        st.depth = depth_state();
        let verts = depth_color_quad();
        let native = render_program(&prog, &st, &verts, 96, 96, false);
        let vm = render_program(&prog, &st, &verts, 96, 96, true);
        assert_identical(&native, &vm);
    }

    #[test]
    fn native_varying_color_alpha_blend_is_bit_identical_to_the_vm() {
        let prog = varying_program();
        let mut st = state(96, 96);
        st.depth = depth_state();
        st.blend = blend_src_alpha();
        let mut verts = depth_color_quad();
        for v in &mut verts {
            v.varyings[3] = 0.5;
        }
        let native = render_program(&prog, &st, &verts, 96, 96, false);
        let vm = render_program(&prog, &st, &verts, 96, 96, true);
        assert_identical(&native, &vm);
    }

    const VS_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    /// Renders one textured triangle with a caller-provided sampler and uniforms.
    fn render_textured(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        uniforms: &[f32],
        force_vm: bool,
    ) -> RenderTarget {
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        raster.set_force_vm(force_vm);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            uniforms,
            &UvSampler,
            st,
            &mut t,
            &mut vm,
        );
        t
    }

    /// A `v_uv` quad covering the target, with the sampler's UVs at its corners.
    fn uv_quad() -> [ClipVertex; 6] {
        let corner = |x: f32, y: f32, u: f32, v: f32| varying(x, y, -0.25, 1.0, &[u, v]);
        [
            corner(-1.0, -1.0, 0.0, 1.0),
            corner(1.0, -1.0, 1.0, 1.0),
            corner(1.0, 1.0, 1.0, 0.0),
            corner(-1.0, -1.0, 0.0, 1.0),
            corner(1.0, 1.0, 1.0, 0.0),
            corner(-1.0, 1.0, 0.0, 0.0),
        ]
    }

    #[test]
    fn native_textured_rgb_const_alpha_is_bit_identical_to_the_vm() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb, 0.25); }
"#;
        let prog = program(VS_UV, FS);
        let kernel = fast_kernels::recognize(&prog, true);
        assert!(
            matches!(
                kernel,
                Some(NativeFragKernel::TexturedModulated {
                    color: fast_kernels::ColorMod::SampleRgbConstAlpha(a),
                    ..
                }) if (a - 0.25).abs() < 1e-9
            ),
            "kernel not recognized: {kernel:?}"
        );
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = uv_quad();
        let native = render_textured(&prog, &st, &verts, &[], false);
        let reference = render_textured(&prog, &st, &verts, &[], true);
        assert_identical(&native, &reference);
        assert_eq!(
            pixel(&native, 32, 32)[3],
            64,
            "literal alpha must land in the tile"
        );
    }

    #[test]
    fn native_textured_affine_is_bit_identical_to_the_vm() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_scale;
uniform vec4 u_bias;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_scale + u_bias; }
"#;
        let prog = program(VS_UV, FS);
        let kernel = fast_kernels::recognize(&prog, true);
        assert!(
            matches!(
                kernel,
                Some(NativeFragKernel::TexturedModulated {
                    color: fast_kernels::ColorMod::Affine { .. },
                    ..
                })
            ),
            "kernel not recognized: {kernel:?}"
        );
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = uv_quad();
        let uniforms = [0.5f32, 0.25, 0.75, 1.0, 0.125, 0.375, 0.5, 0.0];
        let native = render_textured(&prog, &st, &verts, &uniforms, false);
        let reference = render_textured(&prog, &st, &verts, &uniforms, true);
        assert_identical(&native, &reference);
    }

    /// Six vertices of an axis-aligned quad over top-down pixels `[x0, x1) x [y0, y1)` of a
    /// 64x64 target, at clip `z`.
    fn pixel_quad(x0: i32, y0: i32, x1: i32, y1: i32, z: f32) -> [ClipVertex; 6] {
        let cx = |x: i32| (x as f32 / 64.0) * 2.0 - 1.0;
        let cy = |y: i32| 1.0 - (y as f32 / 64.0) * 2.0;
        let (l, r, t, b) = (cx(x0), cx(x1), cy(y0), cy(y1));
        [
            vertex(l, t, z, 1.0),
            vertex(r, t, z, 1.0),
            vertex(r, b, z, 1.0),
            vertex(l, t, z, 1.0),
            vertex(r, b, z, 1.0),
            vertex(l, b, z, 1.0),
        ]
    }

    /// A deferred whole-plane depth clear must leave every untouched row of a partially drawn
    /// tile holding the clear value, not the previous frame's stale depth.
    #[test]
    fn deferred_depth_clear_keeps_untouched_rows_of_a_partial_tile() {
        let prog = red();
        let mut st = state(64, 64);
        st.depth = depth_state();
        // Top-left 8x8 pixels of tile (0, 0), at clip z 0.0 (window depth 0.5).
        let verts = pixel_quad(0, 0, 8, 8, 0.0);
        let render = |defer: bool| {
            let mut t = target(64, 64);
            t.clear_depth(0.9, true, None);
            if !defer {
                t.materialize_depth();
            }
            draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
            t.materialize_depth();
            t
        };
        let deferred = render(true);
        let reference = render(false);
        assert_identical(&deferred, &reference);
        let depth = deferred.depth.as_ref().unwrap();
        assert_eq!(depth[0], 0.5, "the drawn fragment must win");
        assert_eq!(
            depth[16], 0.9,
            "untouched row of a partially drawn tile is stale"
        );
        assert_eq!(depth[40 * 64 + 40], 0.9, "an untouched tile is stale");
    }

    /// The same invariant for stencil: a partial draw must not leave stale bytes in the
    /// untouched rows of the tile it touched.
    #[test]
    fn deferred_stencil_clear_keeps_untouched_rows_of_a_partial_tile() {
        let prog = red();
        let mut st = state(64, 64);
        let replace = StencilFace {
            zpass: StencilOp::Replace,
            ref_val: 0x07,
            ..StencilFace::default()
        };
        st.stencil = StencilState {
            enabled: true,
            front: replace,
            back: replace,
        };
        let verts = pixel_quad(0, 0, 8, 8, 0.0);
        let render = |defer: bool| {
            let mut t = target(64, 64);
            t.clear_stencil(0x2A, 0xFF, None);
            if !defer {
                t.materialize_stencil();
            }
            draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
            t.materialize_stencil();
            t
        };
        let deferred = render(true);
        let reference = render(false);
        assert_identical(&deferred, &reference);
        let stencil = deferred.stencil.as_ref().unwrap();
        assert_eq!(stencil[0], 0x07, "the drawn fragment must win");
        assert_eq!(
            stencil[16], 0x2A,
            "untouched row of a partially drawn tile is stale"
        );
    }

    /// A second deferred clear replaces the previous frame's depth everywhere it was not
    /// redrawn, which a stale plane would report as the first frame's value.
    #[test]
    fn a_second_deferred_clear_replaces_the_previous_frame() {
        let prog = red();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let mut t = target(64, 64);
        t.clear_depth(0.95, true, None);
        draw(
            PrimitiveMode::Triangles,
            &pixel_quad(0, 0, 8, 8, 0.0),
            &prog,
            &st,
            &mut t,
        );
        t.clear_depth(0.9, true, None);
        // Only tile (1, 0) is redrawn after the second clear.
        draw(
            PrimitiveMode::Triangles,
            &pixel_quad(32, 0, 40, 8, 0.0),
            &prog,
            &st,
            &mut t,
        );
        t.materialize_depth();
        let depth = t.depth.as_ref().unwrap();
        assert_eq!(depth[0], 0.9, "the first frame's depth must be gone");
        assert_eq!(depth[32], 0.5, "the second frame's fragment must land");
        assert_eq!(
            depth[32 * 64 + 48],
            0.9,
            "an untouched tile must hold the new clear"
        );
    }

    /// The kernel cached at link time must shade exactly like the per-draw recognition path,
    /// including the depth-only substitution for a fully masked color write.
    #[test]
    fn cached_fast_kernel_matches_per_draw_recognition() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_tint;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
"#;
        let prog = program(VS_UV, FS);
        let kernel = fast_kernels::recognize(&prog, true);
        assert!(kernel.is_some(), "the textured kernel must be recognized");
        let uniforms = [0.5f32, 0.25, 0.75, 1.0];
        let render = |cached: Option<Option<&NativeFragKernel>>, mask: [bool; 4]| {
            let mut st = state(64, 64);
            st.depth = depth_state();
            st.color_mask = mask;
            let verts = uv_quad();
            let mut t = target(64, 64);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            match cached {
                Some(kernel) => {
                    let (flat, stride) = compact_verts(&verts, &prog);
                    raster.draw_primitives_cached(
                        PrimitiveMode::Triangles,
                        &flat,
                        stride,
                        &prog,
                        &uniforms,
                        &UvSampler,
                        &st,
                        &mut t,
                        &mut vm,
                        kernel,
                    )
                }
                None => raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &uniforms,
                    &UvSampler,
                    &st,
                    &mut t,
                    &mut vm,
                ),
            }
            (t, raster.native_kernel.is_some())
        };
        let cached = Some(kernel.as_ref());
        for mask in [[true; 4], [false; 4]] {
            let (uncached, uncached_native) = render(None, mask);
            let (cached_target, cached_native) = render(cached, mask);
            assert_identical(&uncached, &cached_target);
            assert!(
                uncached_native,
                "uncached draw recognizes into the reusable slot"
            );
            assert!(
                !cached_native,
                "a cached draw borrows the kernel without copying it"
            );
            // A cached miss disables the native kernel instead of recognizing again.
            let (miss_target, miss_native) = render(Some(None), mask);
            assert_identical(&uncached, &miss_target);
            assert!(!miss_native, "a cached miss must not recognize again");
        }
    }

    #[test]
    fn native_textured_modulated_is_bit_identical_to_the_vm() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_tint;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
"#;
        let prog = program(VS_UV, FS);
        let mut st = state(64, 64);
        st.depth = depth_state();
        let corner = |x: f32, y: f32, u: f32, v: f32| varying(x, y, -0.25, 1.0, &[u, v]);
        let verts = [
            corner(-1.0, -1.0, 0.0, 1.0),
            corner(1.0, -1.0, 1.0, 1.0),
            corner(1.0, 1.0, 1.0, 0.0),
            corner(-1.0, -1.0, 0.0, 1.0),
            corner(1.0, 1.0, 1.0, 0.0),
            corner(-1.0, 1.0, 0.0, 0.0),
        ];
        let uniforms = [0.5f32, 0.25, 0.75, 1.0];
        let render = |force_vm: bool| {
            let mut t = target(64, 64);
            let mut raster = Rasterizer::new();
            raster.set_force_vm(force_vm);
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &uniforms,
                &UvSampler,
                &st,
                &mut t,
                &mut vm,
            );
            t
        };
        let native = render(false);
        let reference = render(true);
        assert_identical(&native, &reference);
    }

    #[test]
    fn native_depth_only_writes_exact_depth_and_no_color() {
        let prog = red();
        let mut st = state(64, 64);
        st.depth = depth_state();
        st.color_mask = [false; 4];
        let verts = fullscreen(-0.5);
        let native = render_program(&prog, &st, &verts, 64, 64, false);
        let reference = render_program(&prog, &st, &verts, 64, 64, true);
        assert_identical(&native, &reference);
        assert!(
            native.primary_rgba8().unwrap().iter().all(|b| *b == 0),
            "depth-only draw must not write color"
        );
        assert!(
            native.depth.as_ref().unwrap().iter().any(|z| *z < 1.0),
            "depth-only draw must write depth"
        );
    }

    fn grid_quad(n: i32, z: f32, color: [f32; 4]) -> Vec<ClipVertex> {
        let mut out = Vec::new();
        let step = 2.0 / n as f32;
        for iy in 0..n {
            for ix in 0..n {
                let x0 = -1.0 + ix as f32 * step;
                let x1 = x0 + step;
                let y0 = -1.0 + iy as f32 * step;
                let y1 = y0 + step;
                let a = varying(x0, y0, z, 1.0, &color);
                let b = varying(x1, y0, z, 1.0, &color);
                let c = varying(x1, y1, z, 1.0, &color);
                let d = varying(x0, y1, z, 1.0, &color);
                out.extend_from_slice(&[a, b, c, a, c, d]);
            }
        }
        out
    }

    #[test]
    fn hiz_rejects_a_fully_occluded_tile_draw() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let near = grid_quad(2, -0.5, [1.0, 0.0, 0.0, 1.0]);
        let far = grid_quad(4, 0.5, [0.0, 1.0, 0.0, 1.0]);
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &near,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.store_rows_written > 0,
            "the near draw must store its rows"
        );
        let color = t.primary_rgba8().unwrap().to_vec();
        let depth = t.depth.clone().unwrap();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &far,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(
            raster.store_rows_written, 0,
            "Hi-Z must reject the occluded far draw"
        );
        // The persisted whole-tile bound may reject the draw before the per-block walk.
        assert!(
            raster.cache.hiz_skips > 0 || raster.hiz_tiles_skipped > 0,
            "the 8x8 bound must skip quads or the whole tile"
        );
        assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
        assert_eq!(t.depth.as_ref().unwrap(), &depth);
        let (reference, _) = render_sequence(
            64,
            64,
            true,
            |_| {},
            &[
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &near,
                    prog: &prog,
                    state: &st,
                },
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &far,
                    prog: &prog,
                    state: &st,
                },
            ],
        );
        assert_identical(&t, &reference);
    }

    #[test]
    fn hiz_band_skip_matches_untiled_on_odd_height() {
        let prog = untested_program();
        let mut st = state(64, 37);
        st.depth = depth_state();
        let far = grid_quad(4, 0.5, [0.0, 1.0, 0.0, 1.0]);
        let near = grid_quad(4, -0.5, [1.0, 0.0, 0.0, 1.0]);
        let render = |corrupt: bool| {
            let mut t = target(64, 37);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            for (verts, corrupt) in [(&far, false), (&near, corrupt)] {
                raster.cache.corrupt_hiz = corrupt;
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    verts,
                    &prog,
                    &[],
                    &NullSampler,
                    &st,
                    &mut t,
                    &mut vm,
                );
            }
            (t, raster.cache.hiz_skips, raster.hiz_tiles_skipped)
        };
        let (correct, _, _) = render(false);
        let (corrupted, skips, tiles_skipped) = render(true);
        assert!(
            skips > 0 || tiles_skipped > 0,
            "the corrupt bound must skip the near draw"
        );
        assert_ne!(pixel(&corrupted, 32, 36), pixel(&correct, 32, 36));
        let (reference, _) = render_sequence(
            64,
            37,
            true,
            |_| {},
            &[
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &far,
                    prog: &prog,
                    state: &st,
                },
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &near,
                    prog: &prog,
                    state: &st,
                },
            ],
        );
        assert_identical(&correct, &reference);
    }

    #[test]
    fn hiz_bound_corruption_would_flip_the_reject_decision() {
        let mut cache = TileCache::default();
        for y in 0..32usize {
            for x in 0..32usize {
                cache.depth[y * TILE_STRIDE + x] = (x + y) as f32 / 100.0;
            }
        }
        assert!(compute_hiz(&mut cache, 0, 32));
        let block0 = cache.hiz_max[0];
        assert!((block0 - 0.14).abs() < 1e-6, "block 0 max {block0}");
        // A triangle behind the block is rejected; one in front is not.
        assert!(hiz_rejects(0.15, block0, false));
        assert!(!hiz_rejects(0.05, block0, false));
        // Negative control: a corrupt 0.0 bound wrongly rejects the nearer triangle.
        assert!(hiz_rejects(0.05, 0.0, false));
    }

    #[test]
    fn hiz_tightening_stays_off_for_a_discard_draw() {
        const VS_META: &str = r#"
precision highp float;
attribute vec2 a_pos;
varying vec2 v_meta;
void main() { v_meta = a_pos; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS: &str = r#"
precision highp float;
varying vec2 v_meta;
void main() {
    if (v_meta.x * v_meta.y < 0.0) discard;
    gl_FragColor = vec4(v_meta.y > 0.0 ? 1.0 : 0.0, v_meta.y < 0.0 ? 1.0 : 0.0, 0.0, 1.0);
}
"#;
        let prog = program(VS_META, FS);
        assert!(prog.fs.reflection.uses_discard);
        let mut st = state(64, 64);
        st.depth = depth_state();
        // Triangle A (side +1) discards its left half and writes depth on the right.
        // Triangle B (side -1) discards its right half and must draw the left, where the
        // clear depth still lets it through. A discard draw may not tighten `hiz_max`.
        let tri = |z: f32, side: f32| {
            [
                varying(-1.0, -1.0, z, 1.0, &[-1.0, side]),
                varying(3.0, -1.0, z, 1.0, &[3.0, side]),
                varying(-1.0, 3.0, z, 1.0, &[-1.0, side]),
            ]
        };
        let mut verts = Vec::new();
        verts.extend_from_slice(&tri(-0.5, 1.0));
        verts.extend_from_slice(&tri(-0.4, -1.0));
        let (tiled, _) = render_sequence(
            64,
            64,
            false,
            |_| {},
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }],
        );
        let (untiled, _) = render_sequence(
            64,
            64,
            true,
            |_| {},
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&tiled, &untiled);
        assert_eq!(
            pixel(&tiled, 8, 32),
            [0, 255, 0, 255],
            "B must draw the left half"
        );
        assert_eq!(
            pixel(&tiled, 56, 32),
            [255, 0, 0, 255],
            "A must draw the right half"
        );
    }

    #[test]
    fn corrupt_hiz_bound_changes_the_rendered_pixels() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let far = grid_quad(4, 0.5, [0.0, 0.0, 1.0, 1.0]);
        let near = grid_quad(4, -0.5, [1.0, 0.0, 0.0, 1.0]);
        let render = |corrupt: bool| {
            let mut t = target(64, 64);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &far,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            raster.cache.corrupt_hiz = corrupt;
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &near,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            assert!(
                raster.cache.hiz_skips > 0 || !corrupt,
                "the corrupt bound must skip quads"
            );
            t
        };
        let correct = render(false);
        let corrupted = render(true);
        assert_eq!(
            pixel(&correct, 32, 32),
            [255, 0, 0, 255],
            "near draw must win"
        );
        assert_ne!(
            pixel(&corrupted, 32, 32),
            pixel(&correct, 32, 32),
            "a 0.0 bound would wrongly reject the near draw"
        );
    }

    /// A full-screen triangle on the VM path at window depth `(z * 0.5 + 0.5)`.
    fn untested_fullscreen(z: f32, color: [f32; 4]) -> [ClipVertex; 3] {
        [
            varying(-1.0, -1.0, z, 1.0, &color),
            varying(3.0, -1.0, z, 1.0, &color),
            varying(-1.0, 3.0, z, 1.0, &color),
        ]
    }

    /// Runs `draws` on one tiled rasterizer, returning the target and per-draw tile skips.
    fn tiled_tile_skips(w: u32, h: u32, draws: &[TestDraw<'_>]) -> (RenderTarget, Vec<usize>) {
        let mut t = target(w, h);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut skips = Vec::new();
        for d in draws {
            raster.draw_primitives(
                d.mode,
                d.verts,
                d.prog,
                &[],
                &NullSampler,
                d.state,
                &mut t,
                &mut vm,
            );
            skips.push(raster.hiz_tiles_skipped);
        }
        (t, skips)
    }

    #[test]
    fn persistent_hiz_skips_occluded_tiles_across_draws() {
        let prog = untested_program();
        let mut base = state(64, 64);
        base.depth = depth_state();
        let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
        let back = untested_fullscreen(0.6, [0.0, 1.0, 0.0, 1.0]); // window 0.8
        let blended = untested_fullscreen(0.6, [0.0, 0.0, 1.0, 1.0]);
        for func in [CompareFunc::Less, CompareFunc::Lequal] {
            let mut st = base;
            st.depth.func = func;
            let mut st_blend = st;
            st_blend.blend = blend_src_alpha();
            let draws = [
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &front,
                    prog: &prog,
                    state: &st,
                },
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &back,
                    prog: &prog,
                    state: &st,
                },
                TestDraw {
                    mode: PrimitiveMode::Triangles,
                    verts: &blended,
                    prog: &prog,
                    state: &st_blend,
                },
            ];
            let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
            assert_eq!(
                skips[0], 0,
                "{func:?}: the first draw has no persisted bound"
            );
            assert!(
                skips[1] > 0,
                "{func:?}: the occluded opaque draw must skip tiles"
            );
            assert!(
                skips[2] > 0,
                "{func:?}: the occluded blended draw must skip tiles"
            );
            assert_eq!(
                pixel(&tiled, 32, 32),
                [255, 0, 0, 255],
                "{func:?}: front must survive"
            );
            let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
            assert_identical(&tiled, &reference);
        }
    }

    #[test]
    fn persistent_hiz_never_rejects_a_nearer_draw() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
        let near = untested_fullscreen(-0.9, [0.0, 1.0, 0.0, 1.0]); // window 0.05
        let draws = [
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &front,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &near,
                prog: &prog,
                state: &st,
            },
        ];
        let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
        assert_eq!(skips[1], 0, "a nearer draw must not be rejected");
        assert_eq!(
            pixel(&tiled, 32, 32),
            [0, 255, 0, 255],
            "the nearer draw must overwrite"
        );
        let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
        assert_identical(&tiled, &reference);
    }

    #[test]
    fn greater_depth_draw_invalidates_the_persistent_bound() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let mut greater = st;
        greater.depth.func = CompareFunc::Greater;
        let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
        let raised = untested_fullscreen(0.8, [0.0, 1.0, 0.0, 1.0]); // window 0.9
        let middle = untested_fullscreen(0.0, [0.0, 0.0, 1.0, 1.0]); // window 0.5
        let draws = [
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &front,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &raised,
                prog: &prog,
                state: &greater,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &middle,
                prog: &prog,
                state: &st,
            },
        ];
        let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
        assert_eq!(
            skips[2], 0,
            "a GREATER draw must drop the bound, not leave a stale one"
        );
        assert_eq!(
            pixel(&tiled, 32, 32),
            [0, 0, 255, 255],
            "the middle draw must beat 0.9"
        );
        let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
        assert_identical(&tiled, &reference);
    }

    #[test]
    fn polygon_offset_never_falsely_rejects() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let mut offset = st;
        offset.polygon_offset_enabled = true;
        offset.polygon_offset_units = -2_000_000.0;
        // Raw window 0.25, but the negative offset pulls it in front of 0.2.
        let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
        let shifted = untested_fullscreen(-0.5, [0.0, 1.0, 0.0, 1.0]);
        let draws = [
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &front,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &shifted,
                prog: &prog,
                state: &offset,
            },
        ];
        let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
        assert_eq!(
            skips[1], 0,
            "the polygon offset must be part of the lower bound"
        );
        assert_eq!(
            pixel(&tiled, 32, 32),
            [0, 255, 0, 255],
            "the offset draw must pass 0.2"
        );
        let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
        assert_identical(&tiled, &reference);
    }

    #[test]
    fn scissored_clear_drops_the_persistent_bound() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
        let over_clear = untested_fullscreen(-0.2, [0.0, 1.0, 0.0, 1.0]); // window 0.4
        let clear = Rect {
            x: 0,
            y: 56,
            w: 8,
            h: 8,
        }; // GL bottom-left: top-down (0, 0)
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &front,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            t.tile_hiz_max(0, 0).is_some(),
            "the front draw must persist a bound"
        );
        // Raise one 8x8 corner to 0.5; the tile's old 0.2 bound is now wrong.
        t.clear_depth(0.5, true, Some(clear));
        assert_eq!(
            t.tile_hiz_max(0, 0),
            None,
            "a scissored clear must drop the bound"
        );
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &over_clear,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(
            pixel(&t, 4, 4),
            [0, 255, 0, 255],
            "the draw must fill the cleared corner"
        );
        // Reference: the same clear between draws on the per-pixel path.
        let mut reference = target(64, 64);
        let mut untiled = Rasterizer::new();
        untiled.set_force_untiled(true);
        let mut vm = ShaderVm::new();
        untiled.draw_primitives(
            PrimitiveMode::Triangles,
            &front,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut reference,
            &mut vm,
        );
        reference.clear_depth(0.5, true, Some(clear));
        untiled.draw_primitives(
            PrimitiveMode::Triangles,
            &over_clear,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut reference,
            &mut vm,
        );
        assert_identical(&t, &reference);
    }

    #[test]
    fn native_textured_kernel_shades_coarse_vrs() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * vec4(0.75); }
"#;
        let prog = program(VS_UV, FS);
        assert!(
            prog.fs.reflection.trivial.is_none(),
            "the modulated shader is not trivial"
        );
        assert!(
            recognize_fast_kernel(&prog, true, true).is_some_and(NativeFragKernel::writes_color),
            "the test needs a native color kernel"
        );
        let tex = rgba_texture(64, 64, true);
        let bound = coarse_samplers(&tex);
        let mut st = state(64, 64);
        st.depth = depth_state();
        let verts = uv_quad();
        let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
        let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
        assert!(
            pushed > 0,
            "the native kernel must still pack coarse VRS quads"
        );
        assert_vrs_parity(&exact, &vrs, 42.0);
    }

    /// Throughput probe for the cross-draw 8x8 bound: one front grid draw, then 32 fully
    /// occluded grid draws over the same 64 tiles. Ignored by default because it is a timing run.
    #[test]
    #[ignore = "throughput measurement; run with --ignored --nocapture"]
    fn persistent_hiz_overdraw_throughput() {
        use std::time::Instant;
        let prog = untested_program();
        let mut st = state(256, 256);
        st.depth = depth_state();
        let front = grid_quad(16, -0.8, [1.0, 0.0, 0.0, 1.0]); // window 0.1
        let back = grid_quad(16, 0.8, [0.0, 1.0, 0.0, 1.0]); // window 0.9
        let occluded = 32;
        let run = |raster: &mut Rasterizer, t: &mut RenderTarget, vm: &mut ShaderVm| {
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &front,
                &prog,
                &[],
                &NullSampler,
                &st,
                t,
                vm,
            );
            for _ in 0..occluded {
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &back,
                    &prog,
                    &[],
                    &NullSampler,
                    &st,
                    t,
                    vm,
                );
            }
        };
        let time = |persistent: bool| -> (f64, usize) {
            let mut t = target(256, 256);
            let mut raster = Rasterizer::new();
            raster.set_persistent_hiz(persistent);
            let mut vm = ShaderVm::new();
            // One warm pass leaves the VM and scratch buffers initialized outside the timer.
            run(&mut raster, &mut t, &mut vm);
            t.clear_depth(1.0, true, None);
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &front,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            let start = Instant::now();
            for _ in 0..occluded {
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &back,
                    &prog,
                    &[],
                    &NullSampler,
                    &st,
                    &mut t,
                    &mut vm,
                );
            }
            (
                start.elapsed().as_secs_f64() * 1000.0,
                raster.hiz_tiles_skipped,
            )
        };
        let (baseline, base_skips) = time(false);
        let (persistent, skips) = time(true);
        println!(
            "256x256 {occluded} occluded grid draws over 64 tiles: baseline {baseline:.2} ms \
             ({base_skips} tile skips), persistent {persistent:.2} ms ({skips} tile skips), \
             speedup {:.2}x",
            baseline / persistent
        );
        assert_eq!(base_skips, 0, "the baseline must not skip whole tiles");
        assert!(skips > 0, "the persistent bound must skip whole tiles");
        assert!(
            persistent < baseline,
            "the persistent bound must not be slower"
        );
    }

    /// Clip-space `x` for the fractional top-left pixel boundary `s` of a `w`-wide target.
    fn clip_sx(s: f32, w: u32) -> f32 {
        s / w as f32 * 2.0 - 1.0
    }

    /// Clip-space `y` for the fractional top-left pixel boundary `s` of an `h`-tall target.
    fn clip_sy(s: f32, h: u32) -> f32 {
        1.0 - s / h as f32 * 2.0
    }

    /// A triangle smaller than a pixel-centre grid cell paints nothing, so `prepare` must
    /// reject it before the area reciprocal and gradients; a centre-covering triangle still
    /// paints its pixel exactly.
    #[test]
    fn sub_pixel_micro_triangles_are_culled_before_gradients() {
        let prog = red();
        let st = state(8, 8);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut t = target(8, 8);
        let mut verts = Vec::new();
        for i in 0..1000 {
            // A 0.1x0.1 triangle at `k + 0.05`, which misses every centre at `k + 0.5`.
            let (bx, by) = ((i % 8) as f32 + 0.05, ((i / 8) % 8) as f32 + 0.05);
            verts.push(vertex(clip_sx(bx, 8), clip_sy(by, 8), 0.0, 1.0));
            verts.push(vertex(clip_sx(bx + 0.1, 8), clip_sy(by, 8), 0.0, 1.0));
            verts.push(vertex(clip_sx(bx, 8), clip_sy(by + 0.1, 8), 0.0, 1.0));
        }
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.tris.is_empty(),
            "micro-triangles must not be prepared"
        );
        for y in 0..8usize {
            for x in 0..8usize {
                assert_eq!(
                    pixel(&t, x, y),
                    [0, 0, 0, 0],
                    "micro-triangle wrote ({x}, {y})"
                );
            }
        }

        // Negative control: a triangle enclosing centre (5.5, 5.5) still paints pixel (5, 5).
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut t = target(8, 8);
        let verts = [
            vertex(clip_sx(5.0, 8), clip_sy(5.0, 8), 0.0, 1.0),
            vertex(clip_sx(6.5, 8), clip_sy(5.0, 8), 0.0, 1.0),
            vertex(clip_sx(5.0, 8), clip_sy(6.5, 8), 0.0, 1.0),
        ];
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(
            raster.tris.len(),
            1,
            "centre-covering triangle must be prepared"
        );
        assert_eq!(pixel(&t, 5, 5), [255, 0, 0, 255]);
        assert_eq!(pixel(&t, 6, 5), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, 5, 6), [0, 0, 0, 0]);
    }

    /// Back-to-front opaque `LESS` triangles produce the same pixels as the reordered draw,
    /// and the bin order leaves the nearest triangle first so the Hi-Z bound rejects the rest.
    #[test]
    fn front_to_back_less_sort_matches_the_original_order() {
        let fs = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\n\
             void main(){gl_FragColor=v_color;}",
        );
        let st = DrawState {
            depth: DepthState {
                test_enabled: true,
                write_mask: true,
                func: CompareFunc::Less,
                ..DepthState::default()
            },
            ..state(8, 8)
        };
        // Eight full-target quads, farthest first: 16 triangles in back-to-front order.
        let mut verts = Vec::new();
        for layer in 0..8 {
            let z = 0.9 - layer as f32 * 0.1;
            let shade = [layer as f32 / 8.0, 0.5, 0.5, 1.0];
            let quad = [
                varying(clip_x(0, 8), clip_y(0, 8), z, 1.0, &shade),
                varying(clip_x(8, 8), clip_y(0, 8), z, 1.0, &shade),
                varying(clip_x(8, 8), clip_y(8, 8), z, 1.0, &shade),
                varying(clip_x(0, 8), clip_y(8, 8), z, 1.0, &shade),
            ];
            verts.extend_from_slice(&[quad[0], quad[1], quad[2], quad[0], quad[2], quad[3]]);
        }
        let render = |sort: bool| {
            let mut raster = Rasterizer::new();
            raster.set_front_to_back_sort(sort);
            let mut vm = ShaderVm::new();
            let mut t = target(8, 8);
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &fs,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            (raster, t)
        };
        let zmin = |tri: &PreparedTri| tri.z[0].min(tri.z[1]).min(tri.z[2]);
        let (sorted_raster, sorted) = render(true);
        let (reference_raster, reference) = render(false);
        assert_eq!(sorted_raster.tris.len(), 16, "every layer must be prepared");
        assert_identical(&sorted, &reference);
        assert!(sorted_raster.sort_active, "back-to-front draw must sort");
        assert!(!reference_raster.sort_active, "disabled sort must skip");
        // The nearest layer (smallest `z`) must come first in the emitted bin order.
        let order: Vec<usize> = sorted_raster
            .bin_tris
            .iter()
            .map(|&tri| tri as usize)
            .collect();
        assert_eq!(order.len(), 16, "full-target triangles land in one tile");
        assert!(
            order
                .windows(2)
                .all(|w| zmin(&sorted_raster.tris[w[0]]) <= zmin(&sorted_raster.tris[w[1]])),
            "sorted triangles must be nearest-first"
        );
        assert!(zmin(&sorted_raster.tris[order[0]]) < zmin(&sorted_raster.tris[order[15]]));
        // Negative control: the reference kept the caller's back-to-front order.
        assert!(zmin(&reference_raster.tris[0]) > zmin(&reference_raster.tris[15]));
    }

    /// `f32_sort_key` must order every sign, zero, subnormal, infinity, and NaN bit pattern
    /// exactly like `f32::total_cmp`, which is what keeps the radix sort bit-identical.
    #[test]
    fn f32_sort_key_matches_total_cmp() {
        let mut vals = vec![
            f32::NEG_INFINITY,
            -f32::MAX,
            -1.0,
            -f32::MIN_POSITIVE,
            -f32::from_bits(1),
            -0.0,
            0.0,
            f32::from_bits(1),
            f32::MIN_POSITIVE,
            1.0,
            f32::MAX,
            f32::INFINITY,
            f32::NAN,
            -f32::NAN,
            f32::from_bits(0x7f80_0001),
            f32::from_bits(0xff80_0001),
            f32::from_bits(0x7fc0_0001),
            f32::from_bits(0xffc0_0001),
        ];
        for e in 0..=255u32 {
            for m in [0u32, 1, 0x40_0000, 0x7f_ffff] {
                let bits = (e << 23) | m;
                vals.push(f32::from_bits(bits));
                vals.push(f32::from_bits(bits | 0x8000_0000));
            }
        }
        vals.sort_unstable_by_key(|&v| f32_sort_key(v));
        for w in vals.windows(2) {
            assert_eq!(
                f32_sort_key(w[0]).cmp(&f32_sort_key(w[1])),
                w[0].total_cmp(&w[1]),
                "{:?} vs {:?}",
                w[0],
                w[1]
            );
        }
    }

    /// Equal `z_min` triangles keep draw order after front-to-back sorting at both the
    /// insertion-sort and radix-sort sizes, so coplanar layers still resolve first-drawn first.
    #[test]
    fn front_to_back_sort_is_stable_for_coplanar_ties() {
        let fs = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\n\
             void main(){gl_FragColor=v_color;}",
        );
        let st = DrawState {
            depth: DepthState {
                test_enabled: true,
                write_mask: true,
                func: CompareFunc::Less,
                ..DepthState::default()
            },
            ..state(8, 8)
        };
        let zs = [0.5f32, 0.2, 0.5, 0.1, 0.4, 0.2, 0.5, 0.3];
        for quads in [8usize, 32] {
            let mut verts = Vec::new();
            for layer in 0..quads {
                let z = zs[layer % zs.len()];
                let shade = [layer as f32 / quads as f32, 0.5, 0.5, 1.0];
                let quad = [
                    varying(clip_x(0, 8), clip_y(0, 8), z, 1.0, &shade),
                    varying(clip_x(8, 8), clip_y(0, 8), z, 1.0, &shade),
                    varying(clip_x(8, 8), clip_y(8, 8), z, 1.0, &shade),
                    varying(clip_x(0, 8), clip_y(8, 8), z, 1.0, &shade),
                ];
                verts.extend_from_slice(&[quad[0], quad[1], quad[2], quad[0], quad[2], quad[3]]);
            }
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            let mut t = target(8, 8);
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &fs,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            let n = quads * 2;
            assert_eq!(raster.tris.len(), n);
            assert!(raster.sort_active, "unsorted draw must take the sort path");
            let zmin = |tri: &PreparedTri| tri.z[0].min(tri.z[1]).min(tri.z[2]);
            let order = raster.bin_tris.clone();
            assert_eq!(order.len(), n, "full-target triangles land in one tile");
            let original: Vec<u32> = (0..n as u32).collect();
            assert_ne!(order, original, "test draw must force a reorder");
            let mut expected = original;
            expected.sort_by(|&a, &b| {
                zmin(&raster.tris[a as usize]).total_cmp(&zmin(&raster.tris[b as usize]))
            });
            assert_eq!(
                order, expected,
                "stable sort must preserve draw order for equal z_min"
            );
        }
    }

    #[test]
    fn depth_test_disabled_skips_depth_writes_and_takes_solid_path() {
        let prog = red();
        let mut st = state(32, 32);
        st.depth = DepthState {
            test_enabled: false,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let mut t = target(32, 32);
        t.clear_depth(0.75, true, None);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.solid_path_tiles > 0,
            "depth-free solid fill must use the solid path"
        );
        assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
        t.materialize_depth();
        assert!(
            t.depth.as_ref().unwrap().iter().all(|&z| z == 0.75),
            "DEPTH_TEST off must ignore DEPTH_WRITEMASK"
        );

        // Negative control: with the depth test on, the same draw writes depth and leaves
        // the solid path for the generic one.
        let mut on = st;
        on.depth.test_enabled = true;
        let mut t = target(32, 32);
        t.clear_depth(0.75, true, None);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &prog,
            &[],
            &NullSampler,
            &on,
            &mut t,
            &mut vm,
        );
        assert_eq!(
            raster.solid_path_tiles, 0,
            "a depth-tested draw is not the solid path"
        );
        t.materialize_depth();
        assert!(
            t.depth
                .as_ref()
                .unwrap()
                .iter()
                .any(|&z| (z - 0.5).abs() < 1e-6),
            "DEPTH_TEST on must write depth"
        );

        // A gl_FragDepth shader with DEPTH_TEST off still writes no depth.
        let frag_depth = program(VS_BASIC, &fs_frag_depth(0.2, [0.0, 1.0, 0.0, 1.0]));
        let mut t = target(32, 32);
        t.clear_depth(0.75, true, None);
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &frag_depth,
            &st,
            &mut t,
        );
        assert_eq!(pixel(&t, 4, 4), [0, 255, 0, 255]);
        t.materialize_depth();
        assert!(t.depth.as_ref().unwrap().iter().all(|&z| z == 0.75));
    }

    #[test]
    fn lazy_color_load_skips_occluded_tiles_and_preserves_neighbors() {
        let prog = untested_program();
        let mut st = state(32, 32);
        st.depth = depth_state();
        let mut near = colored_quad([1.0, 0.0, 0.0, 1.0]);
        for v in &mut near {
            v.clip[2] = -0.5;
        }
        let mut far = colored_quad([0.0, 1.0, 0.0, 1.0]);
        for v in &mut far {
            v.clip[2] = 0.5;
        }
        let mut t = target(32, 32);
        let mut raster = Rasterizer::new();
        raster.set_persistent_hiz(false);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &near,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.color_rows_loaded > 0,
            "the near draw loads the rows it writes"
        );
        let color = t.primary_rgba8().unwrap().to_vec();
        let depth = t.depth.clone().unwrap();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &far,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(
            raster.color_rows_loaded, 0,
            "an occluded draw must load no color rows"
        );
        assert_eq!(
            raster.cache.loaded_color, 0,
            "deferred color rows stay unloaded"
        );
        assert_eq!(
            raster.store_rows_written, 0,
            "an occluded draw stores no rows"
        );
        assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
        assert_eq!(t.depth.as_ref().unwrap(), &depth);

        // Partial-row opaque draw over a dirty tile copies only its row from the plane.
        let bg = translucent_quad(32, 32, (0, 0, 32, 32), 0.0, [0.2, 0.4, 0.6, 1.0]);
        let bg_st = state(32, 32);
        let dirty_setup = |t: &mut RenderTarget| {
            draw(PrimitiveMode::Triangles, &bg, &prog, &bg_st, t);
            t.clear_depth(0.75, true, None);
        };
        let row = translucent_quad(32, 32, (0, 4, 8, 5), -0.5, [1.0, 0.0, 0.0, 1.0]);
        let mut tiled = target(32, 32);
        dirty_setup(&mut tiled);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &row,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut tiled,
            &mut vm,
        );
        assert_eq!(raster.color_rows_loaded, 1, "only the written row loads");
        assert_eq!(raster.cache.loaded_color, 1u32 << 4);
        assert_eq!(pixel(&tiled, 0, 4), [255, 0, 0, 255]);
        assert_eq!(
            pixel(&tiled, 8, 4),
            [51, 102, 153, 255],
            "neighbor pixel preserved"
        );
        assert_eq!(
            pixel(&tiled, 0, 5),
            [51, 102, 153, 255],
            "neighbor row preserved"
        );
        let (reference, _) = render_sequence(
            32,
            32,
            true,
            dirty_setup,
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &row,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&tiled, &reference);

        // Partial-row blended draw over a clean tile fills only its row from the clear value.
        let blend_prog = alpha_program(false);
        let mut bst = state(32, 32);
        bst.depth = depth_state();
        bst.blend = blend_src_alpha();
        let blend_row = translucent_quad(32, 32, (0, 4, 8, 5), -0.5, [1.0, 0.0, 0.0, 0.5]);
        let clean_setup = |t: &mut RenderTarget| {
            t.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
            t.clear_depth(0.75, true, None);
        };
        let mut tiled = target(32, 32);
        clean_setup(&mut tiled);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &blend_row,
            &blend_prog,
            &[],
            &NullSampler,
            &bst,
            &mut tiled,
            &mut vm,
        );
        assert_eq!(raster.color_rows_loaded, 1, "the blend loads only its row");
        assert_eq!(raster.cache.loaded_color, 1u32 << 4);
        assert_eq!(
            pixel(&tiled, 8, 4),
            [51, 102, 153, 255],
            "neighbor pixel preserved"
        );
        assert_eq!(
            pixel(&tiled, 0, 5),
            [51, 102, 153, 255],
            "neighbor row preserved"
        );
        assert_ne!(
            pixel(&tiled, 0, 4),
            [51, 102, 153, 255],
            "the blended row changed"
        );
        let (reference, _) = render_sequence(
            32,
            32,
            true,
            clean_setup,
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &blend_row,
                prog: &blend_prog,
                state: &bst,
            }],
        );
        assert_identical(&tiled, &reference);
    }

    #[test]
    fn flush_discard_full_quad_matches_pixel_by_pixel() {
        const FS: &str = r#"
precision highp float;
void main() {
    vec2 p = floor(gl_FragCoord.xy);
    if (p.x < 2.0 && p.y < 2.0) discard;
    if (p.x > 4.0 && p.x < 6.0 && p.y > 4.0 && p.y < 6.0) discard;
    gl_FragColor = vec4(p.x / 32.0, p.y / 32.0, 0.5, 1.0);
}
"#;
        let prog = program(VS_BASIC, FS);
        assert!(prog.fs.reflection.uses_discard);
        let mut st = state(32, 32);
        st.depth = depth_state();
        let verts = fullscreen(0.0);
        let mut t = target(32, 32);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.discard_full_quads > 0,
            "surviving full quads take the fast path"
        );
        assert_eq!(
            pixel(&t, 5, 26),
            [0, 0, 0, 0],
            "partial quad discarded pixel"
        );
        assert_ne!(
            pixel(&t, 4, 26),
            [0, 0, 0, 0],
            "partial quad surviving pixel"
        );
        assert_eq!(
            pixel(&t, 0, 31),
            [0, 0, 0, 0],
            "all-discarded quad stays clear"
        );
        assert_eq!(
            t.depth.as_ref().unwrap()[31 * 32],
            1.0,
            "discard keeps depth"
        );
        let (reference, _) = render_sequence(
            32,
            32,
            true,
            |_| {},
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&t, &reference);
    }

    /// Native discard kernels must produce the same RGBA8 and depth pixels as the VM.
    #[test]
    fn native_discard_kernel_matches_the_vm_bit_exactly() {
        const VS_ALPHA: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS_CUTOUT: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (v_color.a < 0.5) discard;
    gl_FragColor = v_color;
}
"#;
        const VS_CLIP: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_normal;
attribute vec3 a_local;
varying vec3 v_normal;
varying vec3 v_local;
void main() {
    v_normal = a_normal;
    v_local = a_local;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
        const FS_CLIP: &str = r#"
precision highp float;
varying vec3 v_normal;
varying vec3 v_local;
void main() {
    if (v_local.y > 0.25) discard;
    vec3 n = normalize(v_normal);
    float diff = max(dot(n, vec3(-0.4, 0.8, 1.0)), 0.0);
    gl_FragColor = vec4(n * diff, 1.0);
}
"#;
        let mut st = state(32, 32);
        st.depth = depth_state();
        let render = |prog: &CompiledProgram, verts: &[ClipVertex], force_vm: bool| {
            let mut t = target(32, 32);
            let mut raster = Rasterizer::new();
            raster.set_force_vm(force_vm);
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                verts,
                prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            t
        };
        let check = |prog: &CompiledProgram, verts: &[ClipVertex], label: &str| {
            let kernel = recognize_fast_kernel(prog, true, true).expect("discard kernel");
            assert!(
                matches!(kernel, NativeFragKernel::Micro(_)),
                "{label}: {kernel:?}"
            );
            assert!(kernel.uses_discard(), "{label}: expected a discard tape");
            let native = render(prog, verts, false);
            let reference = render(prog, verts, true);
            assert_identical(&native, &reference);
            native
        };

        let cutout = program(VS_ALPHA, FS_CUTOUT);
        assert!(cutout.fs.reflection.uses_discard);
        let cutout_verts = [
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.25, 0.0, 0.0]),
            varying(1.0, -1.0, -0.5, 1.0, &[0.0, 0.5, 1.0, 1.0]),
            varying(1.0, 1.0, -0.5, 1.0, &[0.0, 0.5, 1.0, 1.0]),
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.25, 0.0, 0.0]),
            varying(1.0, 1.0, -0.5, 1.0, &[0.0, 0.5, 1.0, 1.0]),
            varying(-1.0, 1.0, -0.5, 1.0, &[1.0, 0.25, 0.0, 0.0]),
        ];
        let native = check(&cutout, &cutout_verts, "alpha cutout");
        assert_eq!(
            pixel(&native, 4, 16),
            [0, 0, 0, 0],
            "left alpha zero must discard"
        );
        assert!(pixel(&native, 28, 16)[3] > 128, "right alpha must survive");
        let depth = native.depth.as_ref().expect("depth attachment");
        assert_eq!(depth[16 * 32 + 4], 1.0, "discarded lane keeps clear depth");
        assert!((depth[16 * 32 + 28] - 0.25).abs() < 1e-6, "survivor depth");

        let clip = program(VS_CLIP, FS_CLIP);
        assert!(clip.fs.reflection.uses_discard);
        let clip_verts = [
            varying(-1.0, -1.0, -0.5, 1.0, &[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
            varying(3.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
            varying(-1.0, 3.0, -0.5, 1.0, &[0.0, 1.0, 0.0, 0.0, 2.0, 0.0]),
        ];
        let native = check(&clip, &clip_verts, "clipping");
        assert_eq!(
            pixel(&native, 16, 4),
            [0, 0, 0, 0],
            "clipped lane must discard"
        );
        assert_eq!(
            pixel(&native, 16, 28)[3],
            255,
            "unclipped lane must survive"
        );
    }

    /// Odd scissor origins clip quads to `tile.x - 1` / `tile.y - 1`, so lazy color-row
    /// loading and partial-quad lane indexing must stay in bounds in debug builds.
    #[test]
    fn odd_scissor_origin_depth_and_blend_do_not_panic() {
        let prog = varying_program();
        let scissors = [
            Rect {
                x: 1,
                y: 0,
                w: 63,
                h: 64,
            },
            Rect {
                x: 0,
                y: 1,
                w: 64,
                h: 63,
            },
            Rect {
                x: 0,
                y: 1,
                w: 64,
                h: 62,
            },
        ];
        for scissor in scissors {
            let mut st = state(64, 64);
            st.scissor = Some(scissor);
            st.depth = depth_state();
            let mut t = target(64, 64);
            let verts = translucent_quad(64, 64, (0, 0, 64, 64), -0.5, [1.0, 0.0, 0.0, 1.0]);
            draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
            assert_eq!(pixel(&t, 1, 1), [255, 0, 0, 255], "depth {scissor:?}");

            let mut blend = state(64, 64);
            blend.scissor = Some(scissor);
            blend.blend = src_alpha_blend(true);
            let mut t = target(64, 64);
            t.clear_color([0.0, 0.0, 0.0, 1.0], [true; 4], None);
            let verts = translucent_quad(64, 64, (0, 0, 64, 64), 0.0, [0.0, 0.0, 1.0, 0.5]);
            draw(PrimitiveMode::Triangles, &verts, &prog, &blend, &mut t);
            assert_eq!(pixel(&t, 1, 1), [0, 0, 128, 255], "blend {scissor:?}");
        }
    }

    /// A quad clipped at an odd tile origin must load the real row before storing it,
    /// leaving untouched neighbors outside the quad intact.
    #[test]
    fn odd_scissor_origin_preserves_neighbor_pixels() {
        let prog = varying_program();
        let mut st = state(64, 64);
        st.scissor = Some(Rect {
            x: 1,
            y: 1,
            w: 63,
            h: 63,
        });
        st.depth = depth_state();
        let mut t = target(64, 64);
        t.clear_color([1.0, 0.0, 0.0, 1.0], [true; 4], None);
        let verts = translucent_quad(64, 64, (1, 2, 2, 4), -0.5, [0.0, 0.0, 1.0, 1.0]);
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 1, 3), [0, 0, 255, 255], "blue inside quad");
        assert_eq!(
            pixel(&t, 20, 2),
            [255, 0, 0, 255],
            "row 2 neighbor must stay red"
        );
        assert_eq!(
            pixel(&t, 20, 3),
            [255, 0, 0, 255],
            "row 3 neighbor must stay red"
        );
    }

    /// Constant-color varying triangles match the VM and untiled paths, including the
    /// interior clean-depth shortcut and a vec3 varying with a literal alpha.
    #[test]
    fn opaque_const_flat_varying_matches_vm_and_untiled() {
        let prog = untested_program();
        let mut st = state(70, 50);
        st.depth = depth_state();
        let red = [1.0, 0.0, 0.0, 1.0];
        let blue = [0.0, 0.0, 1.0, 1.0];
        let quad = [
            varying(-1.0, -1.0, -0.5, 1.0, &red),
            varying(1.0, -1.0, -0.5, 1.0, &red),
            varying(1.0, 1.0, -0.5, 1.0, &red),
            varying(-1.0, -1.0, -0.5, 1.0, &blue),
            varying(1.0, 1.0, -0.5, 1.0, &blue),
            varying(-1.0, 1.0, -0.5, 1.0, &blue),
        ];
        let fast = render_program(&prog, &st, &quad, 70, 50, false);
        let vm = render_program(&prog, &st, &quad, 70, 50, true);
        assert_identical(&fast, &vm);
        let (untiled, _) = render_sequence(
            70,
            50,
            true,
            |_| {},
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &quad,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&fast, &untiled);
        assert_eq!(pixel(&fast, 4, 4), [0, 0, 255, 255]);
        assert_eq!(pixel(&fast, 65, 45), [255, 0, 0, 255]);

        let tri = [
            varying(-1.0, -1.0, -0.5, 1.0, &red),
            varying(3.0, -1.0, -0.5, 1.0, &red),
            varying(-1.0, 3.0, -0.5, 1.0, &red),
        ];
        let fast = render_program(&prog, &st, &tri, 70, 50, false);
        let vm = render_program(&prog, &st, &tri, 70, 50, true);
        assert_identical(&fast, &vm);
        assert_eq!(pixel(&fast, 35, 25), [255, 0, 0, 255]);

        let setup = |t: &mut RenderTarget| t.clear_depth(0.75, true, None);
        let render_z = |z: f32| {
            let verts = [
                varying(-1.0, -1.0, z, 1.0, &red),
                varying(3.0, -1.0, z, 1.0, &red),
                varying(-1.0, 3.0, z, 1.0, &red),
            ];
            let draw = [TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &verts,
                prog: &prog,
                state: &st,
            }];
            let (mut tiled, _) = render_sequence(70, 50, false, setup, &draw);
            let (mut untiled, _) = render_sequence(70, 50, true, setup, &draw);
            tiled.materialize_depth();
            untiled.materialize_depth();
            assert_identical(&tiled, &untiled);
            tiled
        };
        let passed = render_z(-0.5);
        assert_eq!(pixel(&passed, 35, 25), [255, 0, 0, 255]);
        let failed = render_z(0.8);
        assert_eq!(pixel(&failed, 35, 25), [0, 0, 0, 0]);

        const VS_RGB: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_rgb;
varying vec3 v_rgb;
void main() { v_rgb = a_rgb; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS_RGB: &str = r#"
precision mediump float;
varying vec3 v_rgb;
void main() { gl_FragColor = vec4(v_rgb, 0.5); }
"#;
        let prog_rgb = program(VS_RGB, FS_RGB);
        let rgb_quad = [
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
            varying(1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
            varying(1.0, 1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
            varying(1.0, 1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
            varying(-1.0, 1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
        ];
        let fast = render_program(&prog_rgb, &st, &rgb_quad, 70, 50, false);
        let vm = render_program(&prog_rgb, &st, &rgb_quad, 70, 50, true);
        assert_identical(&fast, &vm);
        assert_eq!(pixel(&fast, 35, 25), [255, 0, 0, 128]);
    }

    /// Constant-color triangles with a sloped depth match the VM and untiled paths.
    #[test]
    fn opaque_const_sloped_z_matches_vm_and_untiled() {
        let prog = untested_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let c = [0.25, 0.5, 0.75, 1.0];
        let tri = [
            varying(-1.0, -1.0, -0.8, 1.0, &c),
            varying(3.0, -1.0, 0.2, 2.0, &c),
            varying(-1.0, 3.0, -0.1, 1.0, &c),
        ];
        let fast = render_program(&prog, &st, &tri, 64, 64, false);
        let vm = render_program(&prog, &st, &tri, 64, 64, true);
        assert_identical(&fast, &vm);
        let (untiled, _) = render_sequence(
            64,
            64,
            true,
            |_| {},
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &tri,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&fast, &untiled);
        assert_eq!(pixel(&fast, 32, 32), [64, 128, 191, 255]);

        let small = [
            varying(clip_x(8, 64), clip_y(8, 64), -0.7, 1.0, &c),
            varying(clip_x(56, 64), clip_y(12, 64), 0.1, 2.0, &c),
            varying(clip_x(12, 64), clip_y(56, 64), -0.2, 1.0, &c),
        ];
        let fast = render_program(&prog, &st, &small, 64, 64, false);
        let vm = render_program(&prog, &st, &small, 64, 64, true);
        assert_identical(&fast, &vm);
        let (untiled, _) = render_sequence(
            64,
            64,
            true,
            |_| {},
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &small,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&fast, &untiled);
        assert_eq!(pixel(&fast, 24, 24), [64, 128, 191, 255]);
    }

    /// A flat-varying opaque draw persists a tight Hi-Z bound that rejects a farther draw.
    #[test]
    fn persistent_hiz_tightens_on_flat_varying_draw() {
        let prog = varying_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let mut near = colored_quad([1.0, 0.0, 0.0, 1.0]);
        for v in &mut near {
            v.clip[2] = -0.5;
        }
        let mut far = colored_quad([0.0, 1.0, 0.0, 1.0]);
        for v in &mut far {
            v.clip[2] = 0.5;
        }
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &near,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(raster.store_rows_written > 0);
        let color = t.primary_rgba8().unwrap().to_vec();
        let depth = t.depth.clone().unwrap();
        for ty in 0..2 {
            for tx in 0..2 {
                let hiz = t.tile_hiz_max(tx, ty).expect("persisted bound");
                assert!(hiz.iter().all(|z| (*z - 0.25).abs() < 1e-6), "hiz {hiz:?}");
            }
        }
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &far,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(raster.store_rows_written, 0, "far draw must store no rows");
        assert!(
            raster.hiz_tiles_skipped > 0 || raster.cache.hiz_skips > 0,
            "the bound must reject the far draw"
        );
        assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
        assert_eq!(t.depth.as_ref().unwrap(), &depth);
        let draws = [
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &near,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &far,
                prog: &prog,
                state: &st,
            },
        ];
        let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
        assert_identical(&t, &reference);
    }

    /// Eight front-to-back flat-varying layers reject every tile after the first layer.
    #[test]
    fn overdraw_z_layers_rejected_by_persistent_hiz() {
        let prog = untested_program();
        let mut st = state(96, 64);
        st.depth = depth_state();
        let mut layers = Vec::new();
        for layer in 0..8 {
            let z = -0.8 + layer as f32 * 0.1;
            let color = [0.25, 0.5, 0.75, 1.0];
            layers.push([
                varying(-1.0, -1.0, z, 1.0, &color),
                varying(1.0, -1.0, z, 1.0, &color),
                varying(1.0, 1.0, z, 1.0, &color),
                varying(-1.0, -1.0, z, 1.0, &color),
                varying(1.0, 1.0, z, 1.0, &color),
                varying(-1.0, 1.0, z, 1.0, &color),
            ]);
        }
        let mut t = target(96, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        for (layer, verts) in layers.iter().enumerate() {
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                verts,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            if layer == 0 {
                assert!(raster.store_rows_written > 0, "first layer must draw");
            } else {
                assert_eq!(
                    raster.store_rows_written, 0,
                    "layer {layer} must store no rows"
                );
                assert_eq!(
                    raster.hiz_tiles_skipped, 6,
                    "layer {layer} must skip every tile"
                );
            }
        }
        assert_eq!(pixel(&t, 48, 32), [64, 128, 191, 255]);
        let draws: Vec<TestDraw<'_>> = layers
            .iter()
            .map(|verts| TestDraw {
                mode: PrimitiveMode::Triangles,
                verts,
                prog: &prog,
                state: &st,
            })
            .collect();
        let (reference, _) = render_sequence(96, 64, true, |_| {}, &draws);
        assert_identical(&t, &reference);
    }

    /// Non-flat varyings, `alpha: false`, partial color masks, and solid depth draws stay
    /// bit-identical to their references.
    #[test]
    fn opaque_const_negative_controls_match_reference() {
        let prog = varying_program();
        let mut st = state(64, 64);
        st.depth = depth_state();
        let gradient = [
            varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
            varying(1.0, -1.0, -0.5, 1.0, &[0.0, 1.0, 0.0, 1.0]),
            varying(-1.0, 1.0, -0.5, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        ];
        let fast = render_program(&prog, &st, &gradient, 64, 64, false);
        let vm = render_program(&prog, &st, &gradient, 64, 64, true);
        assert_identical(&fast, &vm);
        let (untiled, _) = render_sequence(
            64,
            64,
            true,
            |_| {},
            &[TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &gradient,
                prog: &prog,
                state: &st,
            }],
        );
        assert_identical(&fast, &untiled);
        assert_ne!(
            pixel(&fast, 4, 10),
            pixel(&fast, 58, 4),
            "varying color must stay gradient"
        );

        let mut flat = colored_quad([1.0, 0.0, 0.0, 0.25]);
        for v in &mut flat {
            v.clip[2] = -0.5;
        }
        let mut alpha_st = st;
        alpha_st.force_opaque_alpha = true;
        let fast = render_program(&prog, &alpha_st, &flat, 64, 64, false);
        let vm = render_program(&prog, &alpha_st, &flat, 64, 64, true);
        assert_identical(&fast, &vm);
        assert_eq!(pixel(&fast, 32, 32), [255, 0, 0, 255]);

        let mut mask_st = st;
        mask_st.color_mask = [true, true, false, true];
        let setup = |t: &mut RenderTarget| {
            t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
        };
        let masked = [TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &flat,
            prog: &prog,
            state: &mask_st,
        }];
        let (tiled, _) = render_sequence(64, 64, false, setup, &masked);
        let (untiled, _) = render_sequence(64, 64, true, setup, &masked);
        assert_identical(&tiled, &untiled);
        assert_eq!(pixel(&tiled, 32, 32), [255, 0, 255, 64]);

        let solid = red();
        let verts = fullscreen(-0.5);
        let fast = render_program(&solid, &st, &verts, 64, 64, false);
        let generic = render_untested(&solid, &generic_state(st), &verts, 64, 64);
        assert_identical(&fast, &generic);
        assert_eq!(pixel(&fast, 32, 32), [255, 0, 0, 255]);
    }

    fn vrs_test_tri(inv_w: [f32; 3], z: [f32; 3]) -> PreparedTri {
        PreparedTri {
            pos: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            z,
            inv_w,
            inv_area: 1.0,
            depth_bias: 0.0,
            min: [0, 0],
            max: [32, 32],
            front_facing: true,
            inv_inv_w: tri_affine_inv_inv_w(inv_w),
            vary_base: 0,
        }
    }

    /// Scalar reference for one 2x2 VRS quad centre, matching the pre-staging formula.
    fn vrs_scalar_center(tri: &PreparedTri, w1: Lane4, w2: Lane4, src: &[f32]) -> (Vec<f32>, f32) {
        let w1s = w1.to_f32s();
        let w2s = w2.to_f32s();
        let c1 = (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25;
        let c2 = (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25;
        let iw = tri.inv_w;
        let mut inv_w = iw[0] + c1 * (iw[1] - iw[0]) + c2 * (iw[2] - iw[0]);
        if inv_w <= 0.0 {
            inv_w = f32::MIN_POSITIVE;
        }
        let inv_inv_w = 1.0 / inv_w;
        let pw1 = c1 * inv_inv_w;
        let pw2 = c2 * inv_inv_w;
        let mut vals = Vec::new();
        for v in src.chunks_exact(3) {
            let [a, d1, d2] = v else { continue };
            vals.push(a + pw1 * d1 + pw2 * d2);
        }
        let zt = tri.z;
        let zc = zt[0] + c1 * (zt[1] - zt[0]) + c2 * (zt[2] - zt[0]) + tri.depth_bias;
        (vals, zc)
    }

    fn assert_f32_same(got: f32, want: f32, what: &str) {
        if want.is_nan() {
            assert!(got.is_nan(), "{what}: got {got}, want NaN");
        } else {
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "{what}: got {got}, want {want}"
            );
        }
    }

    fn fill_vrs_sentinel(raster: &mut Raster<'_>, vary_stride: usize) {
        for v in 0..vary_stride {
            for slot in 0..QUADS_PER_BATCH {
                raster.batch.fs_in[v].0[slot] = Lane4::from_f32s(100.0, 101.0, 102.0, 103.0);
            }
        }
        for slot in 0..QUADS_PER_BATCH {
            raster.batch.depth[slot] = Lane4::from_f32s(-7.0, -8.0, -9.0, -10.0);
        }
    }

    fn with_vrs_raster(vary: &[f32], vary_stride: usize, f: impl FnOnce(&mut Raster<'_>)) {
        let prog = red();
        let st = state(32, 32);
        let mut t = target(32, 32);
        let mut batch = Box::new(Batch::default());
        batch.reset(vary_stride);
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let samplers = NullSampler;
        let mut ctx = Box::new(DrawCtx {
            program: &prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: &st,
            clip: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            height: 32.0,
            vary_stride,
            flat_mask: 0,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: true,
            has_depth: false,
            has_stencil: false,
            cache: CachePlan::default(),
            builtin_mask: 0,
            needs_depth: false,
            has_pixel_test: false,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: false,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: false,
        });
        let mut raster = Raster::new(
            &mut ctx,
            &[],
            vary,
            &mut batch,
            &mut t,
            None,
            &mut vm,
            None,
            &mut hiz,
            &mut consts,
            &mut tile,
        );
        raster.vrs = true;
        raster.vrs_coarse = false;
        f(&mut raster);
    }

    #[test]
    fn vrs_staged_quads_match_scalar_for_partial_and_full_slots() {
        let stride = 2usize;
        let src = [0.25f32, 0.5, -0.125, 0.75, -0.25, 0.375];
        let vary = src;
        let tri = vrs_test_tri([0.5, 1.5, 0.25], [-0.5, 0.5, 0.25]);
        let ws = |i: usize| {
            let x = i as f32 * 0.125;
            (
                Lane4::from_f32s(0.1 + x, 0.2 - x, 0.3 + x * 0.5, 0.4 - x * 0.25),
                Lane4::from_f32s(0.6 - x, 0.5 + x, 0.45 - x * 0.5, 0.35 + x * 0.25),
            )
        };
        for n in [1usize, 2, 3, 4, 5, 16] {
            with_vrs_raster(&vary, stride, |raster| {
                fill_vrs_sentinel(raster, stride);
                let mut exp_v = vec![[[100.0f32, 101.0, 102.0, 103.0]; QUADS_PER_BATCH]; stride];
                let mut exp_depth = [[-7.0f32, -8.0, -9.0, -10.0]; QUADS_PER_BATCH];
                for i in 0..n {
                    let (w1, w2) = ws(i);
                    let z = Lane4::from_f32s(-0.1 + i as f32 * 0.01, 0.2, 0.3, 0.4);
                    raster.push_vrs_quad(
                        &tri,
                        i as i32 * 2,
                        i as i32 * 2,
                        0xF,
                        0xF,
                        w1,
                        w2,
                        z,
                        &src,
                    );
                    let (vals, zc) = vrs_scalar_center(&tri, w1, w2, &src);
                    let slot = (i >> 2) & QUAD_MASK;
                    let lane = i & 3;
                    for (v, val) in vals.iter().enumerate() {
                        exp_v[v][slot][lane] = *val;
                    }
                    exp_depth[slot][lane] = zc;
                }
                raster.finish_staged_vrs(&tri);
                for v in 0..stride {
                    for slot in 0..QUADS_PER_BATCH {
                        let got = raster.batch.fs_in[v].0[slot].to_f32s();
                        for lane in 0..4 {
                            assert_f32_same(
                                got[lane],
                                exp_v[v][slot][lane],
                                &format!("n={n} v={v} slot={slot} lane={lane}"),
                            );
                        }
                    }
                }
                for slot in 0..QUADS_PER_BATCH {
                    let got = raster.batch.depth[slot].to_f32s();
                    for lane in 0..4 {
                        assert_f32_same(
                            got[lane],
                            exp_depth[slot][lane],
                            &format!("n={n} depth slot={slot} lane={lane}"),
                        );
                    }
                }
                if n == 16 {
                    assert_eq!(raster.batch.vrs_quads, 0, "a full batch flushes");
                } else {
                    assert_eq!(raster.batch.vrs_quads, n);
                }
            });
        }
    }

    #[test]
    fn vrs_staged_quads_preserve_lanes_across_two_triangles_in_one_slot() {
        let stride = 1usize;
        let src1 = [0.2f32, 0.4, -0.3];
        let src2 = [0.9f32, -0.6, 0.25];
        let mut vary = Vec::new();
        vary.extend_from_slice(&src1);
        vary.extend_from_slice(&src2);
        let mut tri1 = vrs_test_tri([0.5, 1.25, 0.75], [-0.4, 0.2, 0.6]);
        tri1.vary_base = 0;
        let mut tri2 = vrs_test_tri([1.5, 0.25, 2.0], [0.3, -0.5, 0.1]);
        tri2.vary_base = src1.len();
        with_vrs_raster(&vary, stride, |raster| {
            fill_vrs_sentinel(raster, stride);
            let mut exp_v = [[[100.0f32, 101.0, 102.0, 103.0]; QUADS_PER_BATCH]; 1];
            let mut exp_depth = [[-7.0f32, -8.0, -9.0, -10.0]; QUADS_PER_BATCH];
            let mut push =
                |raster: &mut Raster<'_>, tri: &PreparedTri, count: usize, start: usize| {
                    let src = &vary[tri.vary_base..tri.vary_base + 3 * stride];
                    for i in 0..count {
                        let q = start + i;
                        let k = q as f32;
                        let w1 = Lane4::from_f32s(
                            0.15 + k * 0.03,
                            0.25 - k * 0.02,
                            0.35 + k * 0.01,
                            0.45 - k * 0.04,
                        );
                        let w2 = Lane4::from_f32s(
                            0.55 - k * 0.02,
                            0.65 + k * 0.03,
                            0.75 - k * 0.01,
                            0.85 + k * 0.02,
                        );
                        let z = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
                        raster.push_vrs_quad(tri, q as i32 * 2, 0, 0xF, 0xF, w1, w2, z, src);
                        let (vals, zc) = vrs_scalar_center(tri, w1, w2, src);
                        let slot = (q >> 2) & QUAD_MASK;
                        let lane = q & 3;
                        exp_v[0][slot][lane] = vals[0];
                        exp_depth[slot][lane] = zc;
                    }
                    raster.finish_staged_vrs(tri);
                };
            push(raster, &tri1, 2, 0);
            push(raster, &tri2, 3, 2);
            assert_eq!(raster.batch.vrs_quads, 5);
            assert_eq!(raster.batch.cov & 0x1F, 0x1F);
            for slot in 0..QUADS_PER_BATCH {
                let got = raster.batch.fs_in[0].0[slot].to_f32s();
                for lane in 0..4 {
                    assert_f32_same(
                        got[lane],
                        exp_v[0][slot][lane],
                        &format!("slot={slot} lane={lane}"),
                    );
                }
                let got_z = raster.batch.depth[slot].to_f32s();
                for lane in 0..4 {
                    assert_f32_same(
                        got_z[lane],
                        exp_depth[slot][lane],
                        &format!("depth slot={slot} lane={lane}"),
                    );
                }
            }
        });
    }

    #[test]
    fn vrs_staged_quad_matches_scalar_for_non_positive_and_nan_inv_w() {
        let stride = 1usize;
        let src = [0.4f32, 0.7, -0.5];
        let vary = src;
        let cases = [
            (
                "non_positive",
                vrs_test_tri([0.0, -1.0, -2.0], [-0.2, 0.3, 0.4]),
            ),
            (
                "crosses_zero",
                vrs_test_tri([0.5, -1.0, 0.75], [0.1, -0.4, 0.2]),
            ),
            ("nan", vrs_test_tri([f32::NAN, 0.5, 1.0], [0.0, 0.5, -0.5])),
        ];
        for (name, tri) in cases {
            with_vrs_raster(&vary, stride, |raster| {
                fill_vrs_sentinel(raster, stride);
                let w1 = Lane4::splat_f32(1.0);
                let w2 = Lane4::splat_f32(1.0);
                let z = Lane4::from_f32s(-0.3, 0.1, 0.5, 0.2);
                for i in 0..3 {
                    raster.push_vrs_quad(&tri, i * 2, 0, 0xF, 0xF, w1, w2, z, &src);
                }
                raster.finish_staged_vrs(&tri);
                let (vals, zc) = vrs_scalar_center(&tri, w1, w2, &src);
                let got = raster.batch.fs_in[0].0[0].to_f32s();
                for lane in 0..3 {
                    assert_f32_same(got[lane], vals[0], &format!("{name} lane {lane}"));
                }
                let got_z = raster.batch.depth[0].to_f32s();
                for lane in 0..3 {
                    assert_f32_same(got_z[lane], zc, &format!("{name} z lane {lane}"));
                }
                assert_f32_same(got[3], 103.0, &format!("{name} untouched lane"));
            });
        }
    }

    #[test]
    fn write_pixel_color_rgba32f_and_blended_rgba8_match_slow() {
        let (w, h) = (8u32, 4u32);
        let n = (w * h) as usize;
        let colors = [
            [0.25, 0.5, 0.75, 0.125],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
            [2.5, -3.0, 1e30, 0.0],
            [1.0, 0.0, 0.5, 1.0],
        ];
        for force in [false, true] {
            for att in [0usize, 1] {
                let mut st = state(w, h);
                st.force_opaque_alpha = force;
                st.draw_buffers = [None, None, None, None];
                st.draw_buffers[att] = Some(att);
                let make = || {
                    let mut t = target(w, h);
                    t.colors[att] = Some(ColorPlane::new_rgba32f(w, h));
                    t
                };
                let mut fast = make();
                let mut slow = make();
                for idx in 0..n {
                    let c = colors[idx % colors.len()];
                    write_pixel_color(&st, &mut fast, idx, att, c[0], c[1], c[2], c[3]);
                    write_pixel_color_slow(
                        &st,
                        &mut slow,
                        idx,
                        att,
                        c[0].to_bits(),
                        c[1].to_bits(),
                        c[2].to_bits(),
                        c[3].to_bits(),
                    );
                }
                match (
                    fast.colors[att].as_ref().unwrap(),
                    slow.colors[att].as_ref().unwrap(),
                ) {
                    (ColorPlane::Rgba32F(a), ColorPlane::Rgba32F(b)) => {
                        for (i, (x, y)) in a.iter().zip(b).enumerate() {
                            assert_eq!(
                                x.to_bits(),
                                y.to_bits(),
                                "force={force} att={att} lane {i}"
                            );
                        }
                    }
                    _ => panic!("expected Rgba32F planes"),
                }
            }
        }
        let mut seed = 0x1234_5678u32;
        let mut initial = Vec::with_capacity(n * 4);
        for _ in 0..n * 4 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            initial.push((seed >> 24) as u8);
        }
        let blends = [
            ("src_alpha", src_alpha_blend(false)),
            ("alpha_one", src_alpha_blend(true)),
            ("keep_alpha", src_alpha_keep_alpha_blend()),
            ("premult", premult_blend()),
            ("one_one", one_one_blend()),
            (
                "src_alpha_one",
                src_alpha_one_blend(SrcAlphaOneAlpha::SrcAlpha),
            ),
            (
                "src_alpha_one_alpha_one",
                src_alpha_one_blend(SrcAlphaOneAlpha::One),
            ),
            (
                "src_alpha_one_keep",
                src_alpha_one_blend(SrcAlphaOneAlpha::Keep),
            ),
            (
                "reverse_subtract",
                BlendState {
                    enabled: true,
                    src_rgb: BlendFactor::SrcAlpha,
                    dst_rgb: BlendFactor::OneMinusSrcAlpha,
                    src_alpha: BlendFactor::SrcAlpha,
                    dst_alpha: BlendFactor::OneMinusSrcAlpha,
                    eq_rgb: BlendEquation::ReverseSubtract,
                    eq_alpha: BlendEquation::ReverseSubtract,
                    ..BlendState::default()
                },
            ),
        ];
        for (name, blend) in blends {
            for force in [false, true] {
                let mut st = state(w, h);
                st.blend = blend;
                st.force_opaque_alpha = force;
                let make = || {
                    let mut t = target(w, h);
                    let mut plane = ColorPlane::new_rgba8(w, h);
                    if let ColorPlane::Rgba8(px) = &mut plane {
                        px.bytes.copy_from_slice(&initial);
                    }
                    t.colors[0] = Some(plane);
                    t
                };
                let mut fast = make();
                let mut slow = make();
                for idx in 0..n {
                    let c = colors[idx % colors.len()];
                    write_pixel_color(&st, &mut fast, idx, 0, c[0], c[1], c[2], c[3]);
                    write_pixel_color_slow(
                        &st,
                        &mut slow,
                        idx,
                        0,
                        c[0].to_bits(),
                        c[1].to_bits(),
                        c[2].to_bits(),
                        c[3].to_bits(),
                    );
                }
                let bytes = |t: &RenderTarget| match t.colors[0].as_ref().unwrap() {
                    ColorPlane::Rgba8(px) => px.bytes.clone(),
                    _ => panic!("expected Rgba8"),
                };
                assert_eq!(bytes(&fast), bytes(&slow), "blend {name} force={force}");
            }
        }
    }

    /// Sampler wrapper that hides `fast_2d_unit`, forcing the scalar `sample_2d` fallback.
    struct ScalarSampler<'a>(&'a BoundSamplers<'a>);

    impl TextureSampler for ScalarSampler<'_> {
        fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            self.0.sample_2d(sampler, u, v)
        }

        fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.0.sample_2d_lod(sampler, u, v, lod)
        }

        fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
            self.0.sample_cube(sampler, x, y, z)
        }

        fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.0.texel_fetch_2d(sampler, x, y, lod)
        }

        fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
            self.0.texture_size_2d(sampler, lod)
        }
    }

    /// POT RGBA8 texture with non-linear channels and an optional alpha ramp.
    fn sampled_pot_texture(w: u32, h: u32, alpha_ramp: bool) -> Texture {
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                bytes.extend_from_slice(&[
                    ((x * 17 + y * 29) % 256) as u8,
                    ((x * x * 7 + y * 13) % 256) as u8,
                    ((x * 3 + y * y * 5) % 256) as u8,
                    if alpha_ramp {
                        ((x * 7 + y * 5) % 256) as u8
                    } else {
                        255
                    },
                ]);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("texture upload");
        tex
    }

    const VS_SAMPLED_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_SAMPLED_UV: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;

    fn render_sampled_opaque(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        samplers: &dyn TextureSampler,
        w: u32,
        h: u32,
    ) -> RenderTarget {
        let mut t = target(w, h);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            samplers,
            st,
            &mut t,
            &mut vm,
        );
        t
    }

    /// Interior, edge, perspective, and forced-alpha sampled opaque draws must match the
    /// scalar `sample_2d` path bit for bit under every fast wrap mode.
    #[test]
    fn sampled_opaque_fast_unit_batches_match_scalar_sample_2d() {
        let prog = program(VS_SAMPLED_UV, FS_SAMPLED_UV);
        assert!(matches!(
            prog.fs.reflection.trivial,
            Some(TrivialFragment::Sampled2D { .. })
        ));
        let tex = sampled_pot_texture(32, 32, true);
        let wraps = [
            WrapMode::ClampToEdge,
            WrapMode::Repeat,
            WrapMode::MirroredRepeat,
        ];
        for &wrap in &wraps {
            for force_alpha in [false, true] {
                let mut bound = BoundSamplers::new();
                let sampler = SamplerState {
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                assert!(bound.bind(0, &tex, sampler));
                assert!(
                    bound.fast_2d_unit(0).is_some(),
                    "POT linear unit must resolve"
                );
                let scalar = ScalarSampler(&bound);
                assert!(
                    scalar.fast_2d_unit(0).is_none(),
                    "scalar wrapper must hide the unit"
                );

                // Huge triangle covering the whole target, so every tile is interior.
                let cover = |x: f32, y: f32, z: f32, w: f32| {
                    varying(x, y, z, w, &[x * 0.5 + 0.5, (1.0 - y) * 0.5])
                };
                let affine_verts = [
                    cover(-3.0, 3.0, 0.0, 1.0),
                    cover(7.0, 3.0, 0.0, 1.0),
                    cover(-3.0, -7.0, 0.0, 1.0),
                ];
                let mut st = state(64, 64);
                st.force_opaque_alpha = force_alpha;
                let fast = render_sampled_opaque(&prog, &st, &affine_verts, &bound, 64, 64);
                let slow = render_sampled_opaque(&prog, &st, &affine_verts, &scalar, 64, 64);
                assert_identical(&fast, &slow);
                assert!(fast.primary_rgba8().unwrap().iter().any(|b| *b != 0));

                // Same coverage with varying clip `w`, forcing perspective interpolation.
                let persp_verts = [
                    cover(-3.0, 3.0, 0.0, 1.0),
                    cover(14.0, 6.0, 0.0, 2.0),
                    cover(-12.0, -28.0, 0.0, 4.0),
                ];
                let fast = render_sampled_opaque(&prog, &st, &persp_verts, &bound, 64, 64);
                let slow = render_sampled_opaque(&prog, &st, &persp_verts, &scalar, 64, 64);
                assert_identical(&fast, &slow);

                // Odd scissor origin plus a diagonal quad exercises partial edge quads.
                let mut st = state(70, 50);
                st.force_opaque_alpha = force_alpha;
                st.scissor = Some(Rect {
                    x: 1,
                    y: 1,
                    w: 69,
                    h: 49,
                });
                let quad = [
                    varying(-1.0, -1.0, 0.0, 1.0, &[0.0, 1.0]),
                    varying(1.0, -1.0, 0.0, 1.0, &[1.0, 1.0]),
                    varying(1.0, 1.0, 0.0, 1.0, &[1.0, 0.0]),
                    varying(-1.0, -1.0, 0.0, 1.0, &[0.0, 1.0]),
                    varying(1.0, 1.0, 0.0, 1.0, &[1.0, 0.0]),
                    varying(-1.0, 1.0, 0.0, 1.0, &[0.0, 0.0]),
                ];
                let fast = render_sampled_opaque(&prog, &st, &quad, &bound, 70, 50);
                let slow = render_sampled_opaque(&prog, &st, &quad, &scalar, 70, 50);
                assert_identical(&fast, &slow);

                // Negative control: forced alpha must change the texture alpha bytes.
                if !force_alpha && wrap == WrapMode::ClampToEdge {
                    let mut forced = st;
                    forced.force_opaque_alpha = true;
                    let a = render_sampled_opaque(&prog, &st, &quad, &bound, 70, 50);
                    let b = render_sampled_opaque(&prog, &forced, &quad, &bound, 70, 50);
                    let pa = a.primary_rgba8().unwrap();
                    let pb = b.primary_rgba8().unwrap();
                    assert!(
                        pa.chunks_exact(4)
                            .zip(pb.chunks_exact(4))
                            .any(|(x, y)| x[3] != y[3]),
                        "force_opaque_alpha must affect sampled alpha"
                    );
                }
            }
        }
    }

    /// Packed strip and batch writes must match `sample_into` plus `pack_rgba8_quad` bit
    /// for bit across POT sizes, wraps, odd tile rects, partial coverage, and forced alpha.
    #[test]
    fn sampled_opaque_packed_strip_and_batch_match_sample_into_pack() {
        let sizes = [
            (1u32, 1u32),
            (2, 2),
            (4, 4),
            (8, 4),
            (4, 8),
            (16, 16),
            (32, 32),
        ];
        let wraps = [
            (WrapMode::Repeat, WrapMode::Repeat),
            (WrapMode::ClampToEdge, WrapMode::Repeat),
            (WrapMode::Repeat, WrapMode::ClampToEdge),
            (WrapMode::MirroredRepeat, WrapMode::Repeat),
            (WrapMode::Repeat, WrapMode::MirroredRepeat),
        ];
        let coords = [0.0f32, 0.0625, 0.25, 0.5, 0.75, 0.999, 1.0, 1.25, 2.5, -0.5];
        let mut u_buf = [Lane4::zero(); 4];
        let mut v_buf = [Lane4::zero(); 4];
        for q in 0..4 {
            u_buf[q] = Lane4::from_f32s(
                coords[(q * 3) % coords.len()],
                coords[(q * 3 + 1) % coords.len()],
                coords[(q * 3 + 2) % coords.len()],
                coords[(q * 3 + 4) % coords.len()],
            );
            v_buf[q] = Lane4::from_f32s(
                coords[(q * 2 + 5) % coords.len()],
                coords[(q * 2 + 6) % coords.len()],
                coords[(q * 2 + 7) % coords.len()],
                coords[(q * 2 + 8) % coords.len()],
            );
        }
        let tiles = [
            Rect {
                x: 1,
                y: 3,
                w: 32,
                h: 32,
            },
            Rect {
                x: 2,
                y: 2,
                w: 32,
                h: 32,
            },
        ];
        let strip_pos = [(2, 4), (26, 32)];
        let mut checked = 0usize;
        for &(w, h) in &sizes {
            let tex = sampled_pot_texture(w, h, true);
            for &(wrap_s, wrap_t) in &wraps {
                let mut bound = BoundSamplers::new();
                let sampler = SamplerState {
                    wrap_s,
                    wrap_t,
                    ..SamplerState::default()
                };
                assert!(bound.bind(0, &tex, sampler));
                let unit = bound.fast_2d_unit(0).expect("POT linear unit");
                let mirrored = matches!(wrap_s, WrapMode::MirroredRepeat)
                    || matches!(wrap_t, WrapMode::MirroredRepeat);
                let u16 = Lane16(u_buf);
                let v16 = Lane16(v_buf);
                for alpha_byte in [0u8, 0xFF] {
                    for (ti, &tile) in tiles.iter().enumerate() {
                        let (qx, qy) = strip_pos[ti];
                        let mut probe = [[0u8; 4]; 16];
                        let packed =
                            unit.sample_u8_packed_4quads(&u16, &v16, 0xF, alpha_byte, &mut probe);
                        assert_eq!(packed, !mirrored, "{w}x{h} {wrap_s:?}/{wrap_t:?}");
                        let mut got = TileCache::default();
                        write_sampled_quad_strip(
                            &mut got, tile, unit, &u_buf, &v_buf, qx, qy, alpha_byte,
                        );
                        let mut want = TileCache::default();
                        let active = Lane16([Lane4::all_ones(); 4]);
                        let mut rgba = [Lane16::zero(); 4];
                        unit.sample_into(&u16, &v16, &active, &mut rgba);
                        let ly = (qy - tile.y) as usize;
                        let lx = (qx - tile.x) as usize;
                        for q in 0..4 {
                            let [p0, p1, p2, p3] = pack_rgba8_quad(
                                rgba[0].0[q],
                                rgba[1].0[q],
                                rgba[2].0[q],
                                rgba[3].0[q],
                            );
                            let at = ly * TILE_STRIDE + lx + 2 * q;
                            want.color[at] = [p0[0], p0[1], p0[2], p0[3] | alpha_byte];
                            want.color[at + 1] = [p1[0], p1[1], p1[2], p1[3] | alpha_byte];
                            let bot = at + TILE_STRIDE;
                            want.color[bot] = [p2[0], p2[1], p2[2], p2[3] | alpha_byte];
                            want.color[bot + 1] = [p3[0], p3[1], p3[2], p3[3] | alpha_byte];
                        }
                        assert_eq!(
                            got.color, want.color,
                            "strip {w}x{h} {wrap_s:?}/{wrap_t:?} alpha {alpha_byte}"
                        );
                        checked += 1;

                        let covs = [0xFu32, 0b0101, 0b1010, 0b1110];
                        let mut qx_buf = [0i32; 4];
                        let mut qy_buf = [0i32; 4];
                        let mut cov_buf = [0u32; 4];
                        for q in 0..4 {
                            qx_buf[q] = tile.x + 1 + 2 * q as i32;
                            qy_buf[q] = tile.y + 1 + 2 * (q & 1) as i32;
                            cov_buf[q] = covs[q];
                        }
                        for n in 1..=4usize {
                            let mut got = TileCache::default();
                            let rows = write_sampled_quad_batch(
                                &mut got, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf,
                                n, alpha_byte,
                            );
                            let mut want = TileCache::default();
                            let mut want_rows = 0u32;
                            let active = if n == 4 {
                                Lane16([Lane4::all_ones(); 4])
                            } else {
                                Lane16(core::array::from_fn(|q| {
                                    if q < n {
                                        Lane4::all_ones()
                                    } else {
                                        Lane4::zero()
                                    }
                                }))
                            };
                            let mut rgba = [Lane16::zero(); 4];
                            unit.sample_into(&u16, &v16, &active, &mut rgba);
                            for q in 0..n {
                                let [p0, p1, p2, p3] = pack_rgba8_quad(
                                    rgba[0].0[q],
                                    rgba[1].0[q],
                                    rgba[2].0[q],
                                    rgba[3].0[q],
                                );
                                let px = [
                                    [p0[0], p0[1], p0[2], p0[3] | alpha_byte],
                                    [p1[0], p1[1], p1[2], p1[3] | alpha_byte],
                                    [p2[0], p2[1], p2[2], p2[3] | alpha_byte],
                                    [p3[0], p3[1], p3[2], p3[3] | alpha_byte],
                                ];
                                let qx = qx_buf[q];
                                let qy = qy_buf[q];
                                let cov = cov_buf[q];
                                if cov == 0xF {
                                    let lane0 = ((qy - tile.y) as usize * TILE_STRIDE
                                        + (qx - tile.x) as usize)
                                        & TILE_MASK;
                                    want.color[lane0] = px[0];
                                    want.color[(lane0 + 1) & TILE_MASK] = px[1];
                                    want.color[(lane0 + TILE_STRIDE) & TILE_MASK] = px[2];
                                    want.color[(lane0 + TILE_STRIDE + 1) & TILE_MASK] = px[3];
                                } else {
                                    let mut m = cov;
                                    while m != 0 {
                                        let i = m.trailing_zeros() as usize;
                                        m &= m - 1;
                                        let p = qx + (i as i32 & 1);
                                        let y = qy + (i as i32 >> 1);
                                        let idx = ((y - tile.y) as usize * TILE_STRIDE
                                            + (p - tile.x) as usize)
                                            & TILE_MASK;
                                        want.color[idx] = px[i & 3];
                                    }
                                }
                                want_rows |= quad_row_mask(qy, tile.y, cov);
                            }
                            assert_eq!(
                                got.color, want.color,
                                "batch {w}x{h} {wrap_s:?}/{wrap_t:?} n {n}"
                            );
                            assert_eq!(
                                rows, want_rows,
                                "batch rows {w}x{h} {wrap_s:?}/{wrap_t:?} n {n}"
                            );
                            checked += 1;
                        }
                    }
                }
            }
        }
        assert!(checked > 0);

        let tex = sampled_pot_texture(8, 8, true);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, SamplerState::default()));
        let unit = bound.fast_2d_unit(0).expect("POT linear unit");
        let huge_u = [Lane4::splat_f32(1e30); 4];
        let huge_v = [Lane4::splat_f32(0.5); 4];
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let mut probe = [[0u8; 4]; 16];
        assert!(!unit.sample_u8_packed_4quads(
            &Lane16(huge_u),
            &Lane16(huge_v),
            0xF,
            0,
            &mut probe,
        ));
        let mut got = TileCache::default();
        write_sampled_quad_strip(&mut got, tile, unit, &huge_u, &huge_v, 0, 0, 0xFF);
        let mut want = TileCache::default();
        let mut rgba = [Lane16::zero(); 4];
        let active = Lane16([Lane4::all_ones(); 4]);
        unit.sample_into(&Lane16(huge_u), &Lane16(huge_v), &active, &mut rgba);
        for q in 0..4 {
            let [p0, p1, p2, p3] =
                pack_rgba8_quad(rgba[0].0[q], rgba[1].0[q], rgba[2].0[q], rgba[3].0[q]);
            let at = 2 * q;
            want.color[at] = [p0[0], p0[1], p0[2], p0[3] | 0xFF];
            want.color[at + 1] = [p1[0], p1[1], p1[2], p1[3] | 0xFF];
            want.color[at + TILE_STRIDE] = [p2[0], p2[1], p2[2], p2[3] | 0xFF];
            want.color[at + TILE_STRIDE + 1] = [p3[0], p3[1], p3[2], p3[3] | 0xFF];
        }
        assert_eq!(got.color, want.color, "huge UV fallback");
    }

    /// Sampled opaque renders over POT widths and odd scissor tiles must match the scalar
    /// `sample_2d` path bit for bit under Repeat, ClampToEdge, mirrored fallback, and alpha.
    #[test]
    fn sampled_opaque_packed_render_matches_scalar_across_pot_sizes() {
        let prog = program(VS_SAMPLED_UV, FS_SAMPLED_UV);
        let sizes = [(1u32, 1u32), (2, 4), (4, 2), (8, 8), (16, 4)];
        let wraps = [
            WrapMode::ClampToEdge,
            WrapMode::Repeat,
            WrapMode::MirroredRepeat,
        ];
        let quad = [
            varying(-1.0, -1.0, 0.0, 1.0, &[-0.25, 1.25]),
            varying(1.0, -1.0, 0.0, 1.0, &[1.25, 1.25]),
            varying(1.0, 1.0, 0.0, 1.0, &[1.25, -0.25]),
            varying(-1.0, -1.0, 0.0, 1.0, &[-0.25, 1.25]),
            varying(1.0, 1.0, 0.0, 1.0, &[1.25, -0.25]),
            varying(-1.0, 1.0, 0.0, 1.0, &[-0.25, -0.25]),
        ];
        for &(w, h) in &sizes {
            let tex = sampled_pot_texture(w, h, true);
            for &wrap in &wraps {
                let mut bound = BoundSamplers::new();
                let sampler = SamplerState {
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                assert!(bound.bind(0, &tex, sampler));
                let scalar = ScalarSampler(&bound);
                for force_alpha in [false, true] {
                    let mut st = state(37, 29);
                    st.force_opaque_alpha = force_alpha;
                    st.scissor = Some(Rect {
                        x: 1,
                        y: 1,
                        w: 35,
                        h: 27,
                    });
                    let fast = render_sampled_opaque(&prog, &st, &quad, &bound, 37, 29);
                    let slow = render_sampled_opaque(&prog, &st, &quad, &scalar, 37, 29);
                    assert_identical(&fast, &slow);
                }
            }
        }
    }

    /// Renders one `gl_FragDepth` draw with the SIMD flush or the forced scalar reference.
    #[allow(clippy::too_many_arguments)]
    fn render_frag_depth_draw(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        init_depth: f32,
        init_color: [f32; 4],
        force_scalar: bool,
    ) -> RenderTarget {
        let mut t = target(w, h);
        t.clear_color(init_color, [true; 4], None);
        t.clear_depth(init_depth, true, None);
        let mut raster = Rasterizer::new();
        raster.set_force_scalar_frag_depth(force_scalar);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            st,
            &mut t,
            &mut vm,
        );
        t
    }

    const VS_DEPTH_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute float a_depth;
varying float v_depth;
void main() { v_depth = a_depth; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    fn fs_frag_depth_varying() -> String {
        "#extension GL_EXT_frag_depth : enable\nprecision highp float;\n\
         varying float v_depth;\n\
         void main() { gl_FragDepthEXT = v_depth; gl_FragColor = vec4(0.25, 0.5, 0.75, 1.0); }"
            .to_string()
    }

    /// Uncached `gl_FragDepth` SIMD flush must match the scalar path for every tested
    /// depth function, mask, non-finite/out-of-range depth, discard, and stencil case.
    #[test]
    fn frag_depth_simd_matches_scalar_on_uncached_target() {
        let green = program(VS_BASIC, &fs_frag_depth(0.2, [0.0, 1.0, 0.0, 1.0]));
        let varying_prog = program(VS_DEPTH_VARY, &fs_frag_depth_varying());
        assert!(varying_prog.fs.reflection.writes_frag_depth);
        let depth_tri = |d: f32| {
            [
                varying(-1.0, -1.0, 0.0, 1.0, &[d]),
                varying(3.0, -1.0, 0.0, 1.0, &[d]),
                varying(-1.0, 3.0, 0.0, 1.0, &[d]),
            ]
        };
        let init_color = [0.25, 0.5, 0.75, 1.0];
        let mut st = state(8, 8);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let verts = fullscreen(0.6);
        let render = |prog: &CompiledProgram,
                      st: &DrawState,
                      verts: &[ClipVertex],
                      init_d: f32,
                      init_c: [f32; 4]| {
            let fast = render_frag_depth_draw(prog, st, verts, 8, 8, init_d, init_c, false);
            let slow = render_frag_depth_draw(prog, st, verts, 8, 8, init_d, init_c, true);
            assert_identical(&fast, &slow);
            fast
        };

        let fast = render(&green, &st, &verts, 0.9, init_color);
        assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
        assert!((fast.depth.as_ref().unwrap()[4 * 8 + 4] - 0.2).abs() < 1e-6);

        let fast = render(&green, &st, &verts, 0.1, init_color);
        assert_eq!(pixel(&fast, 4, 4), [64, 128, 191, 255]);
        assert!((fast.depth.as_ref().unwrap()[4 * 8 + 4] - 0.1).abs() < 1e-6);

        let mut lequal = st;
        lequal.depth.func = CompareFunc::Lequal;
        let fast = render(&green, &lequal, &verts, 0.2, init_color);
        assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
        let fast = render(&green, &st, &verts, 0.2, init_color);
        assert_eq!(pixel(&fast, 4, 4), [64, 128, 191, 255]);

        let mut no_write = st;
        no_write.depth.write_mask = false;
        let fast = render(&green, &no_write, &verts, 0.9, init_color);
        assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
        assert!((fast.depth.as_ref().unwrap()[4 * 8 + 4] - 0.9).abs() < 1e-6);

        let mut partial = st;
        partial.color_mask = [true, false, true, false];
        let fast = render(&green, &partial, &verts, 0.9, [0.2, 0.4, 0.6, 0.8]);
        assert_eq!(pixel(&fast, 4, 4), [0, 102, 0, 204]);

        let mut forced = st;
        forced.force_opaque_alpha = true;
        let fast = render(&green, &forced, &verts, 0.9, [0.2, 0.4, 0.6, 0.8]);
        assert_eq!(pixel(&fast, 4, 4)[3], 255);
        let mut forced_partial = forced;
        forced_partial.color_mask = [true, false, true, false];
        let fast = render(&green, &forced_partial, &verts, 0.9, [0.2, 0.4, 0.6, 0.8]);
        assert_eq!(pixel(&fast, 4, 4), [0, 102, 0, 255]);

        let nan = render(&varying_prog, &st, &depth_tri(f32::NAN), 0.9, init_color);
        assert!((nan.depth.as_ref().unwrap()[4 * 8 + 4] - 0.5).abs() < 1e-6);
        let high = render(&varying_prog, &st, &depth_tri(4.0), 0.9, init_color);
        assert_eq!(pixel(&high, 4, 4), [64, 128, 191, 255]);
        let low = render(&varying_prog, &st, &depth_tri(-2.0), 0.9, init_color);
        assert!((low.depth.as_ref().unwrap()[4 * 8 + 4]).abs() < 1e-6);

        const FS_DISCARD_DEPTH: &str = r#"
#extension GL_EXT_frag_depth : enable
precision highp float;
void main() {
    gl_FragDepthEXT = gl_FragCoord.x < 4.5 ? 0.1 : 0.9;
    if (gl_FragCoord.y < 3.0) discard;
    gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
        let discard_prog = program(VS_BASIC, FS_DISCARD_DEPTH);
        let discard = render(&discard_prog, &st, &verts, 0.5, init_color);
        assert_eq!(pixel(&discard, 4, 0), [64, 128, 191, 255]);
        assert_eq!(pixel(&discard, 1, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&discard, 6, 4), [64, 128, 191, 255]);

        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 0x33,
            write_mask: 0xFF,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        let mut stencil_st = st;
        stencil_st.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        let fast = render(&green, &stencil_st, &verts, 0.9, init_color);
        assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
        assert_eq!(fast.stencil.as_ref().unwrap()[4 * 8 + 4], 0x33);
    }

    fn cached_frag_depth_state(
        func: CompareFunc,
        write_mask: bool,
        color_mask: [bool; 4],
        force_opaque_alpha: bool,
    ) -> DrawState {
        let mut st = state(32, 32);
        st.depth = DepthState {
            test_enabled: true,
            write_mask,
            func,
            ..DepthState::default()
        };
        st.color_mask = color_mask;
        st.force_opaque_alpha = force_opaque_alpha;
        st
    }

    fn cached_frag_depth_setup(batch: &mut Batch, cache: &mut TileCache) {
        batch.quads = 2;
        batch.qx[0] = 0;
        batch.qy[0] = 0;
        batch.qx[1] = 2;
        batch.qy[1] = 0;
        for (i, d) in cache.depth.iter_mut().enumerate() {
            *d = if i % 3 == 0 { 0.5 } else { 0.9 };
        }
        for (i, px) in cache.color.iter_mut().enumerate() {
            *px = [(i % 256) as u8, 0x40, 0x80, 0x20];
        }
        batch.depth[0] = Lane4::from_f32s(0.4, 0.6, 0.2, 0.95);
        batch.depth[1] = Lane4::from_f32s(0.3, 0.5, 0.7, 0.1);
        let slot = frag_out::DEPTH as usize;
        batch.outs[slot / 4][slot % 4].0[0] = Lane4::from_f32s(0.2, 0.9, f32::NAN, -2.0);
        batch.outs[slot / 4][slot % 4].0[1] = Lane4::from_f32s(4.0, f32::INFINITY, 0.25, 0.85);
        batch.outs[0][0].0[0] = Lane4::from_f32s(1.0, 0.5, 0.25, 0.75);
        batch.outs[0][1].0[0] = Lane4::from_f32s(0.0, 0.25, 0.5, 0.75);
        batch.outs[0][2].0[0] = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
        batch.outs[0][3].0[0] = Lane4::from_f32s(1.0, 0.5, 0.25, 0.0);
        batch.outs[0][0].0[1] = Lane4::from_f32s(0.9, 0.8, 0.7, 0.6);
        batch.outs[0][1].0[1] = Lane4::from_f32s(0.2, 0.3, 0.4, 0.5);
        batch.outs[0][2].0[1] = Lane4::from_f32s(0.6, 0.7, 0.8, 0.9);
        batch.outs[0][3].0[1] = Lane4::from_f32s(0.4, 0.3, 0.2, 0.1);
    }

    type CachedFlushOut = (Vec<[u8; 4]>, Vec<f32>, Vec<u8>, u32, u32, u32);

    fn run_cached_frag_depth(st: &DrawState, force_scalar: bool, alive: u32) -> CachedFlushOut {
        let prog = red();
        let mut t = target(32, 32);
        let mut batch = Box::new(Batch::default());
        batch.reset(0);
        let mut cache = TileCache::default();
        cache.loaded_color = u32::MAX;
        cached_frag_depth_setup(&mut batch, &mut cache);
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let samplers = NullSampler;
        {
            let mut ctx = Box::new(DrawCtx {
                program: &prog,
                fs_uniforms: &[],
                samplers: &samplers,
                state: st,
                clip: Rect {
                    x: 0,
                    y: 0,
                    w: 32,
                    h: 32,
                },
                height: 32.0,
                vary_stride: 0,
                flat_mask: 0,
                uses_discard: false,
                fast_color: None,
                fast_rgba: None,
                fast_packed: None,
                color_outputs: 1,
                writes_color: true,
                has_depth: true,
                has_stencil: st.stencil.enabled,
                cache: CachePlan::default(),
                builtin_mask: 0,
                needs_depth: true,
                has_pixel_test: true,
                opaque_direct_color: false,
                color_is_rgba8: true,
                force_opaque_alpha: st.force_opaque_alpha,
                line_batching: false,
                frag_depth: true,
                vrs_2x2: false,
            });
            let mut raster = Raster::new(
                &mut ctx,
                &[],
                &[],
                &mut batch,
                &mut t,
                Some(&mut cache),
                &mut vm,
                None,
                &mut hiz,
                &mut consts,
                &mut tile,
            );
            raster.force_scalar_frag_depth = force_scalar;
            raster.flush_single_frag_depth(alive, true);
        }
        (
            cache.color.to_vec(),
            cache.depth.to_vec(),
            cache.stencil.to_vec(),
            cache.dirty_color,
            cache.dirty_depth,
            cache.dirty_stencil,
        )
    }

    /// The cached `gl_FragDepth` SIMD path must match the scalar tile-cache path,
    /// including partial masks, depth writes, non-finite depths, and stencil fallback.
    #[test]
    fn frag_depth_cached_simd_matches_scalar() {
        let cases = [
            (CompareFunc::Less, true, [true; 4], false, 0xFF),
            (CompareFunc::Lequal, true, [true; 4], false, 0x0F),
            (CompareFunc::Less, false, [true; 4], false, 0xFF),
            (
                CompareFunc::Less,
                true,
                [true, false, true, false],
                false,
                0xFF,
            ),
            (
                CompareFunc::Lequal,
                true,
                [false, false, false, false],
                true,
                0xFF,
            ),
            (
                CompareFunc::Less,
                true,
                [true, true, false, true],
                true,
                0x35,
            ),
        ];
        for (i, &(func, write_mask, color_mask, force_alpha, alive)) in cases.iter().enumerate() {
            let st = cached_frag_depth_state(func, write_mask, color_mask, force_alpha);
            let fast = run_cached_frag_depth(&st, false, alive);
            let slow = run_cached_frag_depth(&st, true, alive);
            assert_eq!(fast, slow, "cached frag depth case {i}");
        }

        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 0x3C,
            write_mask: 0xFF,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        let mut st = cached_frag_depth_state(CompareFunc::Less, true, [true; 4], false);
        st.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        let fast = run_cached_frag_depth(&st, false, 0xFF);
        let slow = run_cached_frag_depth(&st, true, 0xFF);
        assert_eq!(fast, slow, "stencil fallback must match scalar");
        assert_eq!(fast.2[0], 0x3C, "stencil zpass must still run");
        assert_eq!(
            fast.2[1], 0,
            "a failing depth lane must not write stencil zpass"
        );
        assert_eq!(fast.5 & 1, 1, "stencil row must be marked dirty");
    }

    /// Equal-depth prepass shading with `depthMask(false)` must match the generic path bit
    /// for bit, and the balanced VRS packing must keep per-pixel depth and silhouette.
    #[test]
    fn equal_depth_write_false_matches_generic_and_vrs() {
        let (w, h) = (64u32, 64u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let prog = alpha_program(false);
        let prepass_verts = translucent_quad(w, h, (0, 0, 64, 64), -0.5, [0.0, 0.0, 0.0, 1.0]);
        let mut prepass = state(w, h);
        prepass.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        prepass.color_mask = [false; 4];
        let mut equal_verts = Vec::new();
        equal_verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (4, 4, 52, 48),
            -0.5,
            [0.8, 0.2, 0.1, 1.0],
        ));
        equal_verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (20, 10, 60, 58),
            -0.5,
            [0.1, 0.7, 0.3, 1.0],
        ));
        // A far quad must fail the EQUAL test everywhere.
        equal_verts.extend_from_slice(&translucent_quad(
            w,
            h,
            (0, 0, 64, 64),
            0.0,
            [0.9, 0.9, 0.9, 1.0],
        ));
        let mut equal = state(w, h);
        equal.depth = DepthState {
            test_enabled: true,
            write_mask: false,
            func: CompareFunc::Equal,
            ..DepthState::default()
        };

        let mut fast = target(w, h);
        fast.clear_color(clear, [true; 4], None);
        draw(
            PrimitiveMode::Triangles,
            &prepass_verts,
            &prog,
            &prepass,
            &mut fast,
        );
        draw(
            PrimitiveMode::Triangles,
            &equal_verts,
            &prog,
            &equal,
            &mut fast,
        );

        let mut reference = target(w, h);
        reference.clear_color(clear, [true; 4], None);
        draw(
            PrimitiveMode::Triangles,
            &prepass_verts,
            &prog,
            &prepass,
            &mut reference,
        );
        draw(
            PrimitiveMode::Triangles,
            &equal_verts,
            &prog,
            &generic_state(equal),
            &mut reference,
        );
        assert_identical(&fast, &reference);

        let mut vrs = target(w, h);
        vrs.clear_color(clear, [true; 4], None);
        draw(
            PrimitiveMode::Triangles,
            &prepass_verts,
            &prog,
            &prepass,
            &mut vrs,
        );
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(true);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &equal_verts,
            &prog,
            &[],
            &NullSampler,
            &equal,
            &mut vrs,
            &mut vm,
        );
        assert!(
            raster.vrs_quads_pushed > 0,
            "Equal VRS must queue quad centres"
        );
        assert_vrs_parity(&fast, &vrs, 34.0);
    }

    /// Depth-only draws must skip shading and write the same depth as the generic path for
    /// both a masked color target and a depth-only FBO, leaving color untouched.
    #[test]
    fn depth_only_fast_path_matches_generic_and_leaves_color_untouched() {
        let (w, h) = (48u32, 40u32);
        let clear = [0.2, 0.3, 0.4, 1.0];
        let prog = alpha_program(false);
        let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);

        let mut masked = state(w, h);
        masked.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        masked.color_mask = [false; 4];
        let mut fast = target(w, h);
        fast.clear_color(clear, [true; 4], None);
        let mut reference = target(w, h);
        reference.clear_color(clear, [true; 4], None);
        let mut untouched = target(w, h);
        untouched.clear_color(clear, [true; 4], None);
        draw(PrimitiveMode::Triangles, &verts, &prog, &masked, &mut fast);
        draw(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &generic_state(masked),
            &mut reference,
        );
        assert_identical(&fast, &reference);
        assert_eq!(fast.primary_rgba8(), untouched.primary_rgba8());
        assert!(fast.depth.as_ref().unwrap().iter().any(|z| *z < 1.0));

        let mut depth_only = state(w, h);
        depth_only.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Lequal,
            ..DepthState::default()
        };
        let mut fast = RenderTarget::with_colors(w, h, &[], true, false).expect("depth target");
        let mut reference =
            RenderTarget::with_colors(w, h, &[], true, false).expect("depth target");
        draw(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &depth_only,
            &mut fast,
        );
        draw(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &generic_state(depth_only),
            &mut reference,
        );
        assert_identical(&fast, &reference);
        assert!(fast.depth.as_ref().unwrap().iter().any(|z| *z < 1.0));
    }

    /// The canvas blend families routed through the 4-wide cached SIMD path must stay
    /// bit-identical to the scalar `blend_rgba` general path, including forced alpha.
    #[test]
    fn simd_canvas_blend_modes_match_scalar_reference() {
        let (w, h) = (70u32, 50u32);
        let clear = [0.08, 0.08, 0.12, 1.0];
        let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
        let prog = alpha_program(false);
        let modes = [
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::One,
                eq_rgb: BlendEquation::Subtract,
                eq_alpha: BlendEquation::Add,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::One,
                eq_rgb: BlendEquation::ReverseSubtract,
                eq_alpha: BlendEquation::Add,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::ConstantAlpha,
                dst_rgb: BlendFactor::OneMinusConstantAlpha,
                src_alpha: BlendFactor::ConstantAlpha,
                dst_alpha: BlendFactor::OneMinusConstantAlpha,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::Add,
                constant_color: [0.65, 0.35, 0.85, 0.55],
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::SrcColor,
                dst_rgb: BlendFactor::OneMinusSrcColor,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::OneMinusSrcAlpha,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::Subtract,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::ConstantColor,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::OneMinusConstantAlpha,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::ReverseSubtract,
                constant_color: [0.3, 0.7, 0.5, 0.4],
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::OneMinusSrcColor,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::OneMinusSrcColor,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::Add,
                ..BlendState::default()
            },
        ];
        for blend in modes {
            for force in [false, true] {
                let mut st = state(w, h);
                st.blend = blend;
                st.force_opaque_alpha = force;
                assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
                let fast = render_blended(&prog, &st, &verts, w, h, clear);
                let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                assert_pixels_close(&fast, &reference, 0);
                assert_eq!(fast.depth, reference.depth);
            }
        }
    }

    /// Deferred spotlight volume shape: `GREATER`, `depthMask(false)`, additive blend, and
    /// `discard` on half the pixels. The read-only early-Z path must reject depth-failing
    /// quads before shading, keep discarded lanes out of the blend, and match the generic
    /// path bit for bit. Writing depth with `GREATER` must stay on the generic path.
    #[test]
    fn deferred_spotlights_greater_discard_blend_matches_generic() {
        const FS_DISCARD_X: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (gl_FragCoord.x < 20.0) discard;
    gl_FragColor = vec4(abs(v_color.rgb), v_color.a);
}
"#;
        let (w, h) = (40u32, 40u32);
        let clear = [0.05, 0.15, 0.25, 1.0];
        let prog = program(VS_VARY, FS_DISCARD_X);
        assert!(prog.fs.reflection.uses_discard);
        assert_ne!(prog.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
        assert!(prog.fs.reflection.trivial.is_none());
        let quad = |rect: (i32, i32, i32, i32), z_top: f32, z_bot: f32, rgb: [f32; 3]| {
            let (x0, y0, x1, y1) = rect;
            let corner = |px: i32, py: i32, z: f32, a: f32| {
                varying(
                    clip_x(px, w),
                    clip_y(py, h),
                    z,
                    1.0,
                    &[rgb[0], rgb[1], rgb[2], a],
                )
            };
            [
                corner(x0, y0, z_top, 0.1),
                corner(x1, y0, z_top, 0.9),
                corner(x1, y1, z_bot, 0.9),
                corner(x0, y0, z_top, 0.1),
                corner(x1, y1, z_bot, 0.9),
                corner(x0, y1, z_bot, 0.1),
            ]
        };
        let mut verts = Vec::new();
        verts.extend_from_slice(&quad((4, 4, 36, 30), -0.2, 0.4, [0.8, 0.1, 0.2]));
        verts.extend_from_slice(&quad((10, 8, 38, 36), 0.0, 0.5, [0.1, 0.6, 0.9]));
        let mut st = state(w, h);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: false,
            func: CompareFunc::Greater,
            ..DepthState::default()
        };
        st.blend = one_one_blend();
        assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::OneOne);
        let run = |prog: &CompiledProgram, st: &DrawState| -> (RenderTarget, usize) {
            let mut t = target(w, h);
            t.clear_color(clear, [true; 4], None);
            t.clear_depth(0.5, true, None);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                prog,
                &[],
                &NullSampler,
                st,
                &mut t,
                &mut vm,
            );
            (t, raster.read_only_zless_quads)
        };
        let (fast, quads) = run(&prog, &st);
        assert!(
            quads > 0,
            "GREATER discard blend must use the read-only early-Z path"
        );
        let (reference, generic_quads) = run(&prog, &generic_state(st));
        assert_eq!(generic_quads, 0, "generic path must not take the fast path");
        assert_identical(&fast, &reference);

        // Negative control: GREATER with depth writes cannot early-Z before the shader.
        let mut writing = st;
        writing.depth.write_mask = true;
        assert_eq!(
            blend_fast_kind(&writing, true, 1, true),
            BlendFastKind::None
        );
        let (neg, neg_quads) = run(&prog, &writing);
        assert_eq!(neg_quads, 0);
        assert_identical(&neg, &run(&prog, &generic_state(writing)).0);

        let plain = alpha_program(false);
        let (plain_fast, plain_quads) = run(&plain, &writing);
        assert_eq!(
            plain_quads, 0,
            "non-discard GREATER write must stay generic"
        );
        assert_identical(&plain_fast, &run(&plain, &generic_state(writing)).0);
    }

    /// Read-only `EQUAL`/`GREATER`/`GEQUAL` with `discard` and `depthMask(false)` must take
    /// the fine-quad early-Z path for opaque and additive-blend draws, leave depth untouched,
    /// and match the generic path; the same funcs with depth writes must stay generic.
    #[test]
    fn read_only_depth_discard_opaque_and_blend_match_generic() {
        let (w, h) = (32u32, 32u32);
        let clear = [0.1, 0.2, 0.3, 1.0];
        let prog = alpha_program(true);
        assert!(prog.fs.reflection.uses_discard);
        for func in [
            CompareFunc::Equal,
            CompareFunc::Greater,
            CompareFunc::Gequal,
        ] {
            let z_bot = if func == CompareFunc::Equal { 0.0 } else { 0.4 };
            let rgb = [0.8, 0.3, 0.2];
            let corner = |px: i32, py: i32, z: f32, a: f32| {
                varying(
                    clip_x(px, w),
                    clip_y(py, h),
                    z,
                    1.0,
                    &[rgb[0], rgb[1], rgb[2], a],
                )
            };
            let verts = [
                corner(4, 4, 0.0, 0.1),
                corner(28, 4, 0.0, 0.9),
                corner(28, 28, z_bot, 0.9),
                corner(4, 4, 0.0, 0.1),
                corner(28, 28, z_bot, 0.9),
                corner(4, 28, z_bot, 0.1),
            ];
            for blend in [false, true] {
                let mut st = state(w, h);
                st.depth = DepthState {
                    test_enabled: true,
                    write_mask: false,
                    func,
                    ..DepthState::default()
                };
                if blend {
                    st.blend = one_one_blend();
                }
                let run = |st: &DrawState| -> (RenderTarget, usize) {
                    let mut t = target(w, h);
                    t.clear_color(clear, [true; 4], None);
                    t.clear_depth(0.5, true, None);
                    let mut raster = Rasterizer::new();
                    let mut vm = ShaderVm::new();
                    raster.draw_primitives(
                        PrimitiveMode::Triangles,
                        &verts,
                        &prog,
                        &[],
                        &NullSampler,
                        st,
                        &mut t,
                        &mut vm,
                    );
                    (t, raster.read_only_zless_quads)
                };
                let (fast, quads) = run(&st);
                assert!(
                    quads > 0,
                    "func {func:?} blend {blend} must use the read-only early-Z path"
                );
                let (reference, ref_quads) = run(&generic_state(st));
                assert_eq!(ref_quads, 0);
                assert_identical(&fast, &reference);

                let mut writing = st;
                writing.depth.write_mask = true;
                let (neg, neg_quads) = run(&writing);
                assert_eq!(
                    neg_quads, 0,
                    "func {func:?} blend {blend} with depth writes must stay generic"
                );
                assert_identical(&neg, &run(&generic_state(writing)).0);
            }
        }
    }
}
