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
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use crate::math::trunc_i32_bounded_v128;
use crate::math::{Lane16, Lane4};
use crate::shader::gale::{GaleCubeDesc, GaleTex2DDesc, GALE_MAX_CUBE_UNITS, GALE_MAX_TEX2D_UNITS};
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
use crate::texture::{CoarseLodSampler, Fast2DUnit, Grad2DLodSampler};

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

pub(crate) mod fast_kernels;

pub use self::fast_kernels::Fast2DTable;
pub use crate::shader::gale::TapeAux;
pub(crate) use self::fast_kernels::NativeFragKernel;

/// Gale 2D descriptors stored on the heap so `Fast2DTable` keeps a stable pointer.
pub(super) type GaleDescs = [GaleTex2DDesc; GALE_MAX_TEX2D_UNITS];

/// Gale cube descriptors stored on the heap so `Fast2DTable` keeps a stable pointer.
pub(super) type GaleCubeDescs = [GaleCubeDesc; GALE_MAX_CUBE_UNITS];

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
const MAX_POINT_SIZE: f32 = 1024.0;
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
/// Clipped box spans where 4x4 super-quads beat per-quad shading: one super-quad per axis
/// and six pixels on at least one axis, so tiny 4..5px triangles stay crisp on 2x2 VRS.
const VRS_COARSE_SPAN: i32 = 6;
/// Clipped box span both axes need before the coarse walk is considered at all: one super-quad.
const VRS_COARSE_MIN: i32 = 4;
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
/// Per-triangle sort scratch bytes: one `u64` sort entry and one `u32` z key, with slack.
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

/// Per-tile Hi-Z coverage written by the current triangle and running max depth.
struct HizState {
    written: [u64; 16],
    written_z: [f32; 16],
    tri_blocks: u16,
    tainted: bool,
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
    /// `0.0` otherwise. Negative marks a collapsed axis-aligned rect.
    inv_inv_w: f32,
    /// First of `3 * vary_stride` interleaved `(v0, v1-v0, v2-v0)` values in the arena.
    vary_base: usize,
}

/// One pre-projected unique vertex of an indexed triangle draw.
#[derive(Clone, Copy, Default)]
struct ProjectedVert {
    sx: f32,
    sy: f32,
    z: f32,
    inv_w: f32,
    /// Low six bits: frustum half-space outcode. Bit 6: needs clipping. Bit 7: bad `w`.
    mask: u8,
}

/// Bit set in `ProjectedVert::mask` when the vertex needs the clipping path.
const PROJ_NEEDS_CLIP: u8 = 1 << 6;
/// Bit set in `ProjectedVert::mask` when `project_clip` would reject the vertex.
const PROJ_REJECT_W: u8 = 1 << 7;
/// Low six bits of `ProjectedVert::mask`: frustum half-space outcode.
const PROJ_OUTCODE_MASK: u8 = 0x3F;

/// Indexed triangle input for the dedup fast path.
#[derive(Clone, Copy)]
struct IndexedTriangles<'a> {
    /// Per-index unique-vertex slot, in draw order.
    slots: &'a [u32],
    /// Unique vertices per instance.
    unique_len: usize,
    /// Instances packed into the vertex stream.
    instances: usize,
}

/// One directed edge plane `e(x, y) = a*x + b*y + c` with its fill rule.
#[derive(Clone, Copy)]
struct Edge {
    a: f32,
    b: f32,
    c: f32,
    top_left: bool,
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
    /// Per-lane analytic screen-space UV gradients for tight 2x2 VRS mipmap LOD.
    vrs_du_dx: Lane16,
    vrs_du_dy: Lane16,
    vrs_dv_dx: Lane16,
    vrs_dv_dy: Lane16,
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
    /// Reusable Gale 2D descriptors that `fast_2d.gale_descs_ptr` points into.
    pub(super) gale_descs: Box<GaleDescs>,
    /// Reusable Gale cube descriptors that `fast_2d.gale_cube_descs_ptr` points into.
    pub(super) gale_cube_descs: Box<GaleCubeDescs>,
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

/// Reusable scratch for cold polygon clipping and triangle fanning.
struct ClipScratch {
    poly: ClipPoly,
    scratch: ClipPoly,
    proj: [[f32; 4]; MAX_CLIP_VERTS],
    va: [f32; MAX_VARYING_SLOTS],
    vb: [f32; MAX_VARYING_SLOTS],
    vc: [f32; MAX_VARYING_SLOTS],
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
    /// Tile footprint and rejection data per prepared triangle.
    tri_tiles: Vec<TileRange>,
    /// `f32_sort_key` of each prepared triangle's minimum depth, parallel to `tris`.
    tri_z_keys: Vec<u32>,
    /// Packed `(f32_sort_key(z_min) << 32) | tri_index` entries, sorted when active.
    sort_a: Vec<u64>,
    /// True when `sort_a` holds the front-to-back triangle order for `build_bins`.
    sort_active: bool,
    clip_scratch: Box<ClipScratch>,
    /// Pre-projected unique vertices for the indexed triangle fast path.
    proj_verts: Vec<ProjectedVert>,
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
    /// Context quality toggle: allow 2x2 VRS on `NEAREST`-filtered samplers. Off unless
    /// `set_vrs_nearest` enables it.
    vrs_nearest: bool,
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

/// Turns triangle lists, strips, and fans into prepared screen-space triangles.
struct Binner<'a> {
    ctx: &'a DrawCtx<'a>,
    tris: &'a mut Vec<PreparedTri>,
    tri_z_keys: &'a mut Vec<u32>,
    vary: &'a mut Vec<f32>,
    bin_counts: &'a mut [u32],
    tri_tiles: &'a mut Vec<TileRange>,
    tiles_x: i32,
    max_scratch_bytes: usize,
    tris_cap: usize,
    vary_cap: usize,
    /// Live projected-vertex bytes reserved by an indexed draw, zero otherwise.
    proj_bytes: usize,
    oom: bool,
}

/// Triangle that passed winding, culling, and screen-bounds checks, before varyings.
/// `tri.vary_base` is filled in by `commit`, once the arena offset is known.
struct PreparedPush {
    tri: PreparedTri,
    /// True when normalization swapped vertices 1 and 2 to make the area positive.
    swapped: bool,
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
    fast_2d: Fast2DTable<'a>,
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
    /// Varying UV slot pair for analytic gradient LOD under tight 2x2 VRS, when eligible.
    vrs_uv_slots: Option<(u16, u16)>,
    /// Active tile's clipped column span `[tile_col_lo, tile_col_hi)` for lazy color loads.
    tile_col_lo: i32,
    tile_col_hi: i32,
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
    /// Test-only: forces full-width tile load/store as the column-clipped reference.
    #[cfg(test)]
    disable_col_clip: bool,
}

mod bin;
mod clip;
mod dispatch;
mod flush;
mod flush_blend;
mod flush_f32;
mod flush_mrt;
mod flush_opaque;
mod geometry;
mod lines_points;
mod pack;
mod pixel;
mod rasterizer;
mod rect;
mod run;
mod sampled;
mod setup;
#[cfg(test)]
mod tests;
mod tile_cache;
mod tile_store;
mod tile_walk;
mod tile_walk_const;
mod tile_walk_zless;
mod untested;
mod vrs;
mod vrs_walk;

use self::bin::*;
use self::clip::*;
use self::dispatch::*;
use self::flush_blend::*;
use self::flush_f32::*;
use self::geometry::*;
use self::pack::*;
use self::pixel::*;
use self::rect::*;
#[allow(unused_imports)]
use self::sampled::*;
use self::setup::*;
use self::tile_cache::*;
use self::tile_store::*;
use self::tile_walk::*;
use self::vrs::*;
