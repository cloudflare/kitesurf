// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::clear::{fill_alpha_255, fill_clean_tiles, fill_clean_tiles_in_rect, fill_f32_span};
use super::geometry::{dst_topdown_region, rect_fits_plane, row_span};
use super::plane::{plane_len, ColorFormat, ColorPlane, TileClean, TILE_CLEAN_SIZE};
use super::state::Rect;
use crate::math::Lane4;
use crate::shader::ir::MAX_MRT_OUTPUTS;
use std::rc::Rc;

/// Largest supported render-target width or height.
pub const MAX_TARGET_DIM: u32 = 4096;

/// 1.0 in IEEE-754 binary16, the opaque alpha of an RGBA16F plane.
const F16_ONE: u16 = 0x3C00;

/// One 8x8 Hi-Z depth block: 16 f32 bounds as four quads so copies vectorize.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
struct HzBlock([Lane4; 4]);

impl HzBlock {
    #[inline(always)]
    fn splat(value: f32) -> Self {
        Self([Lane4::splat_f32(value); 4])
    }

    #[inline(always)]
    fn from_f32s(v: [f32; 16]) -> Self {
        let [a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3] = v;
        Self([
            Lane4::from_f32s(a0, a1, a2, a3),
            Lane4::from_f32s(b0, b1, b2, b3),
            Lane4::from_f32s(c0, c1, c2, c3),
            Lane4::from_f32s(d0, d1, d2, d3),
        ])
    }

    #[inline(always)]
    fn to_f32s(self) -> [f32; 16] {
        let a = self.0[0].to_f32s();
        let b = self.0[1].to_f32s();
        let c = self.0[2].to_f32s();
        let d = self.0[3].to_f32s();
        [
            a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3], d[0], d[1],
            d[2], d[3],
        ]
    }
}

/// Mutable depth plane, isolating a plane shared with a texture through copy-on-write.
#[inline]
pub(crate) fn depth_plane_mut(depth: &mut Option<Rc<Vec<f32>>>) -> Option<&mut [f32]> {
    depth
        .as_mut()
        .map(|plane| Rc::make_mut(plane).as_mut_slice())
}

/// Off-screen framebuffer with up to `MAX_MRT_OUTPUTS` color planes, depth and stencil.
#[derive(Clone, Debug)]
pub struct RenderTarget {
    pub width: u32,
    pub height: u32,
    /// Color attachments; slot 0 is the primary plane and is always allocated.
    pub colors: [Option<ColorPlane>; MAX_MRT_OUTPUTS],
    pub depth: Option<Rc<Vec<f32>>>,
    pub stencil: Option<Vec<u8>>,
    /// Which grid tiles of each plane still equal a clear value.
    pub clean: TileClean,
    /// Per-frame dirty bitset on the same 32x32 grid: a set bit means the frame wrote
    /// that tile, so a host can upload only the bounding rectangle.
    frame_dirty: Vec<u64>,
    /// Persistent conservative max depth per 8x8 block of each 32x32 grid tile.
    hiz_blocks: Vec<HzBlock>,
    /// Bit `i` set when `hiz_blocks[i]` bounds every depth pixel of tile `i`.
    hiz_valid: Vec<u64>,
    /// True when the last rasterized draw passed and committed at least one sample.
    pub(crate) samples_passed: bool,
}

impl RenderTarget {
    /// Zero-sized target with no planes, used as a placeholder for an incomplete FBO.
    pub(crate) fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            colors: core::array::from_fn(|_| None),
            depth: None,
            stencil: None,
            clean: TileClean::default(),
            frame_dirty: Vec::new(),
            hiz_blocks: Vec::new(),
            hiz_valid: Vec::new(),
            samples_passed: false,
        }
    }

    /// Fresh Hi-Z storage: every block bound is the depth clear value `1.0`.
    fn hiz_fresh(width: u32, height: u32) -> (Vec<HzBlock>, Vec<u64>) {
        let (tiles_x, tiles_y) = TileClean::grid(width, height);
        let blocks = vec![HzBlock::splat(1.0); tiles_x * tiles_y];
        let valid = vec![!0u64; TileClean::words(tiles_x, tiles_y)];
        (blocks, valid)
    }

    /// No Hi-Z storage, for a target that allocated no depth plane.
    fn hiz_none() -> (Vec<HzBlock>, Vec<u64>) {
        (Vec::new(), Vec::new())
    }

    /// Marks every grid tile's Hi-Z bound as the whole-plane clear value.
    pub(super) fn set_hiz_all(&mut self, value: f32) {
        self.hiz_valid.fill(!0);
        self.hiz_blocks.fill(HzBlock::splat(value));
    }

    /// Allocates a target, rejecting either dimension above `MAX_TARGET_DIM` (0x0 allowed).
    pub fn new(
        width: u32,
        height: u32,
        has_depth: bool,
        has_stencil: bool,
    ) -> Result<Self, &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("render target dimensions exceed MAX_TARGET_DIM");
        }
        let count = plane_len(width, height, 1);
        let mut colors: [Option<ColorPlane>; MAX_MRT_OUTPUTS] = core::array::from_fn(|_| None);
        colors[0] = Some(ColorPlane::new_rgba8(width, height));
        let mut clean = TileClean::default();
        clean.reset(width, height, true, has_depth, has_stencil);
        let frame_dirty = vec![!0u64; Self::frame_dirty_words(width, height)];
        let (hiz_blocks, hiz_valid) = if has_depth {
            Self::hiz_fresh(width, height)
        } else {
            Self::hiz_none()
        };
        Ok(Self {
            width,
            height,
            colors,
            depth: if has_depth {
                Some(Rc::new(vec![1.0; count]))
            } else {
                None
            },
            stencil: if has_stencil {
                Some(vec![0; count])
            } else {
                None
            },
            clean,
            frame_dirty,
            hiz_blocks,
            hiz_valid,
            samples_passed: false,
        })
    }

    /// Allocates `formats.len()` color planes with the exact per-attachment storage format.
    /// An empty slice allocates a depth/stencil-only target, as a depth-only FBO needs.
    pub fn with_colors(
        width: u32,
        height: u32,
        formats: &[ColorFormat],
        has_depth: bool,
        has_stencil: bool,
    ) -> Result<Self, &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("render target dimensions exceed MAX_TARGET_DIM");
        }
        if formats.len() > MAX_MRT_OUTPUTS {
            return Err("render target has too many color planes");
        }
        let colors: [Option<ColorPlane>; MAX_MRT_OUTPUTS] =
            core::array::from_fn(|i| formats.get(i).map(|f| f.allocate(width, height)));
        let count = plane_len(width, height, 1);
        let color0_f32 = formats.first().is_some_and(|f| f.is_float());
        let color0 = matches!(formats.first(), Some(ColorFormat::Rgba8)) || color0_f32;
        let mut clean = TileClean::fresh(width, height, color0, has_depth, has_stencil);
        clean.color0_f32 = color0_f32;
        clean.color0_f32_val = [0; 4];
        let frame_dirty = vec![!0u64; Self::frame_dirty_words(width, height)];
        let (hiz_blocks, hiz_valid) = if has_depth {
            Self::hiz_fresh(width, height)
        } else {
            Self::hiz_none()
        };
        Ok(Self {
            width,
            height,
            colors,
            depth: if has_depth {
                Some(Rc::new(vec![1.0; count]))
            } else {
                None
            },
            stencil: if has_stencil {
                Some(vec![0; count])
            } else {
                None
            },
            clean,
            frame_dirty,
            hiz_blocks,
            hiz_valid,
            samples_passed: false,
        })
    }

    /// Reallocates every existing plane at the new size; contents are reset.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("render target dimensions exceed MAX_TARGET_DIM");
        }
        if width == self.width && height == self.height {
            return Ok(());
        }
        for slot in &mut self.colors {
            let Some(plane) = slot else { continue };
            let format = plane.format();
            *plane = format.allocate(width, height);
        }
        let count = plane_len(width, height, 1);
        if self.depth.is_some() {
            self.depth = Some(Rc::new(vec![1.0; count]));
        }
        if self.stencil.is_some() {
            self.stencil = Some(vec![0; count]);
        }
        self.width = width;
        self.height = height;
        let (color0, color0_f32) = match self.colors.first() {
            Some(Some(ColorPlane::Rgba8(px))) => (!px.srgb, false),
            Some(Some(plane)) if plane.format().is_float() => (true, true),
            _ => (false, false),
        };
        self.clean.reset(
            width,
            height,
            color0,
            self.depth.is_some(),
            self.stencil.is_some(),
        );
        self.clean.color0_f32 = color0_f32;
        self.clean.color0_f32_val = [0; 4];
        self.frame_dirty.clear();
        self.frame_dirty
            .resize(Self::frame_dirty_words(width, height), !0u64);
        let (hiz_blocks, hiz_valid) = if self.depth.is_some() {
            Self::hiz_fresh(width, height)
        } else {
            Self::hiz_none()
        };
        self.hiz_blocks = hiz_blocks;
        self.hiz_valid = hiz_valid;
        Ok(())
    }

    /// Bytes retained by all color, depth and stencil planes.
    pub fn byte_size(&self) -> usize {
        let colors: usize = self
            .colors
            .iter()
            .flatten()
            .map(ColorPlane::byte_size)
            .sum();
        let depth = self.depth.as_ref().map_or(0, |d| d.len() * 4);
        let stencil = self.stencil.as_ref().map_or(0, Vec::len);
        colors + depth + stencil
    }

    /// True when the 32x32 grid tile at (`tx`, `ty`) still equals the color clear value.
    pub fn is_color0_tile_clean(&self, tx: usize, ty: usize) -> bool {
        self.clean.is_color0_tile_clean(tx, ty)
    }

    /// The packed linear RGBA8 value every clean color tile holds.
    pub fn clear_color0_val(&self) -> [u8; 4] {
        self.clean.color0_val
    }

    /// True when the 32x32 grid tile at (`tx`, `ty`) still equals the depth clear value.
    pub fn is_depth_tile_clean(&self, tx: usize, ty: usize) -> bool {
        self.clean.is_depth_tile_clean(tx, ty)
    }

    /// The depth value every clean depth tile holds.
    pub fn clear_depth_val(&self) -> f32 {
        self.clean.depth_val
    }

    /// Conservative max depth per 8x8 block of the 32x32 grid tile at (`tx`, `ty`), or
    /// `None` when no trustworthy bound is known. A clean tile holds exactly the clear value.
    pub(crate) fn tile_hiz_max(&self, tx: usize, ty: usize) -> Option<[f32; 16]> {
        if self.is_depth_tile_clean(tx, ty) {
            return Some(HzBlock::splat(self.clear_depth_val()).to_f32s());
        }
        let (tiles_x, _) = TileClean::grid(self.width, self.height);
        let index = ty.checked_mul(tiles_x)?.checked_add(tx)?;
        let word = *self.hiz_valid.get(index / 64)?;
        if (word >> (index % 64)) & 1 == 0 {
            return None;
        }
        self.hiz_blocks.get(index).map(|block| block.to_f32s())
    }

    /// Stores a bound that covers every depth pixel of grid tile (`tx`, `ty`) and marks it valid.
    pub(crate) fn set_tile_hiz_max(&mut self, tx: usize, ty: usize, blocks: [f32; 16]) {
        let (tiles_x, _) = TileClean::grid(self.width, self.height);
        let Some(index) = ty.checked_mul(tiles_x).and_then(|i| i.checked_add(tx)) else {
            return;
        };
        let Some(slot) = self.hiz_blocks.get_mut(index) else {
            return;
        };
        *slot = HzBlock::from_f32s(blocks);
        if let Some(word) = self.hiz_valid.get_mut(index / 64) {
            *word |= 1u64 << (index % 64);
        }
    }

    /// Drops the bound for grid tile (`tx`, `ty`), after a draw that could raise its depth.
    pub(crate) fn invalidate_tile_hiz(&mut self, tx: usize, ty: usize) {
        let (tiles_x, tiles_y) = TileClean::grid(self.width, self.height);
        let Some(index) = ty.checked_mul(tiles_x).and_then(|i| i.checked_add(tx)) else {
            return;
        };
        if index >= tiles_x.saturating_mul(tiles_y) {
            return;
        }
        if let Some(word) = self.hiz_valid.get_mut(index / 64) {
            *word &= !(1u64 << (index % 64));
        }
    }

    /// Drops every tile bound, after a mutation that can change depth arbitrarily.
    pub(crate) fn invalidate_hiz(&mut self) {
        self.hiz_valid.fill(0);
    }

    /// True when the 32x32 grid tile at (`tx`, `ty`) still equals the stencil clear value.
    pub fn is_stencil_tile_clean(&self, tx: usize, ty: usize) -> bool {
        self.clean.is_stencil_tile_clean(tx, ty)
    }

    /// The stencil value every clean stencil tile holds.
    pub fn clear_stencil_val(&self) -> u8 {
        self.clean.stencil_val
    }

    /// True while a whole-plane depth clear still has not written the backing plane.
    pub fn is_depth_deferred(&self) -> bool {
        self.clean.depth_deferred
    }

    /// True while a whole-plane stencil clear still has not written the backing plane.
    pub fn is_stencil_deferred(&self) -> bool {
        self.clean.stencil_deferred
    }

    /// Forgets every clean tile, after a mutation that is not a whole-plane clear.
    pub fn invalidate_all_clean(&mut self) {
        self.materialize_all();
        self.clean.invalidate_all();
        self.invalidate_hiz();
    }

    /// Writes the deferred depth clear value into every tile that is still clean.
    /// Tiles a draw already stored hold valid backing rows, so only clean ones are filled.
    pub fn materialize_depth(&mut self) {
        if !self.clean.depth_deferred {
            return;
        }
        let value = self.clean.depth_val;
        let (w, h) = (self.width, self.height);
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        let clean = &self.clean.depth;
        if let Some(buf) = depth_plane_mut(&mut self.depth) {
            if TileClean::all_clean(clean, tiles_x, tiles_y) {
                let len = w as usize * h as usize;
                if let Some(plane) = buf.get_mut(..len) {
                    fill_f32_span(plane, value);
                }
            } else {
                fill_clean_tiles(buf, w, h, tiles_x, tiles_y, clean, value);
            }
        }
        self.clean.depth_deferred = false;
    }

    /// Writes the deferred stencil clear value into every tile that is still clean.
    pub fn materialize_stencil(&mut self) {
        if !self.clean.stencil_deferred {
            return;
        }
        let value = self.clean.stencil_val;
        let (w, h) = (self.width, self.height);
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        let clean = &self.clean.stencil;
        if let Some(buf) = self.stencil.as_mut() {
            if TileClean::all_clean(clean, tiles_x, tiles_y) {
                let len = w as usize * h as usize;
                if let Some(plane) = buf.get_mut(..len) {
                    plane.fill(value);
                }
            } else {
                fill_clean_tiles(buf, w, h, tiles_x, tiles_y, clean, value);
            }
        }
        self.clean.stencil_deferred = false;
    }

    /// Materializes both deferred scalar planes.
    pub fn materialize_all(&mut self) {
        self.materialize_depth();
        self.materialize_stencil();
    }

    /// Fills the clean depth tiles a pixel rect touches, before a read or a store.
    pub fn materialize_depth_rect(&mut self, rect: Rect) {
        if !self.clean.depth_deferred {
            return;
        }
        let value = self.clean.depth_val;
        let (w, h) = (self.width, self.height);
        let clean = &self.clean.depth;
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        if let Some(buf) = depth_plane_mut(&mut self.depth) {
            fill_clean_tiles_in_rect(buf, w, h, tiles_x, tiles_y, clean, rect, value);
        }
    }

    /// Fills the clean stencil tiles a pixel rect touches, before a read or a store.
    pub fn materialize_stencil_rect(&mut self, rect: Rect) {
        if !self.clean.stencil_deferred {
            return;
        }
        let value = self.clean.stencil_val;
        let (w, h) = (self.width, self.height);
        let clean = &self.clean.stencil;
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        if let Some(buf) = self.stencil.as_mut() {
            fill_clean_tiles_in_rect(buf, w, h, tiles_x, tiles_y, clean, rect, value);
        }
    }

    /// Records that `rect` no longer holds the color clear value.
    pub fn mark_color0_dirty(&mut self, rect: Rect) {
        self.clean.mark_color0_dirty(rect);
        self.mark_frame_dirty(rect);
    }

    /// Records that `rect` no longer holds the depth clear value.
    pub fn mark_depth_dirty(&mut self, rect: Rect) {
        self.clean.mark_depth_dirty(rect);
    }

    /// Records that `rect` no longer holds the stencil clear value.
    pub fn mark_stencil_dirty(&mut self, rect: Rect) {
        self.clean.mark_stencil_dirty(rect);
    }

    /// Words in the per-frame dirty bitset for a `width` x `height` target.
    fn frame_dirty_words(width: u32, height: u32) -> usize {
        let (tiles_x, tiles_y) = TileClean::grid(width, height);
        TileClean::words(tiles_x, tiles_y)
    }

    /// Marks every 32x32 tile the top-down `rect` touches as written this frame.
    pub fn mark_frame_dirty(&mut self, rect: Rect) {
        self.mark_frame_dirty_xywh(rect.x, rect.y, rect.w, rect.h);
    }

    /// Marks every tile a top-down `(x, y, w, h)` rect touches; scalar args avoid an ABI slot.
    pub(super) fn mark_frame_dirty_xywh(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let (tiles_x, tiles_y) = TileClean::grid(self.width, self.height);
        if tiles_x == 0 || tiles_y == 0 || w <= 0 || h <= 0 {
            return;
        }
        let tx0 = (x.max(0) as usize) / TILE_CLEAN_SIZE;
        let ty0 = (y.max(0) as usize) / TILE_CLEAN_SIZE;
        let tx1 = (((x + w).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let ty1 = (((y + h).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let tx1 = tx1.min(tiles_x - 1);
        let ty1 = ty1.min(tiles_y - 1);
        if tx0 > tx1 || ty0 > ty1 {
            return;
        }
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let index = ty * tiles_x + tx;
                if let Some(word) = self.frame_dirty.get_mut(index / 64) {
                    *word |= 1u64 << (index % 64);
                }
            }
        }
    }

    /// Marks every tile dirty, for a mutation that can touch the whole plane.
    pub fn mark_frame_dirty_all(&mut self) {
        self.frame_dirty.fill(!0u64);
    }

    /// Resets the per-frame dirty bitset after the frame's writes were consumed.
    pub fn clear_frame_dirty_tiles(&mut self) {
        self.frame_dirty.fill(0);
    }

    /// Top-down `[x, y, w, h]` enclosing every dirty 32x32 tile, or `None` when none is set.
    pub fn frame_dirty_rect(&self) -> Option<[u32; 4]> {
        let (tiles_x, tiles_y) = TileClean::grid(self.width, self.height);
        if tiles_x == 0 || tiles_y == 0 {
            return None;
        }
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let index = ty * tiles_x + tx;
                let Some(word) = self.frame_dirty.get(index / 64) else {
                    continue;
                };
                if (word >> (index % 64)) & 1 == 0 {
                    continue;
                }
                min_x = min_x.min(tx);
                min_y = min_y.min(ty);
                max_x = max_x.max(tx);
                max_y = max_y.max(ty);
            }
        }
        if min_x == usize::MAX {
            return None;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let x0 = (min_x * TILE_CLEAN_SIZE).min(width);
        let y0 = (min_y * TILE_CLEAN_SIZE).min(height);
        let x1 = ((max_x + 1) * TILE_CLEAN_SIZE).min(width);
        let y1 = ((max_y + 1) * TILE_CLEAN_SIZE).min(height);
        Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
    }

    /// Forces the primary plane's alpha channel opaque, for `alpha: false` contexts.
    pub fn force_opaque_alpha(&mut self) {
        match self.colors.first_mut().and_then(Option::as_mut) {
            Some(ColorPlane::Rgba8(bytes)) => {
                fill_alpha_255(&mut bytes.bytes);
                if !bytes.srgb {
                    // Every pixel's alpha is now 255, so a clean tile keeps its RGB value.
                    self.clean.color0_val[3] = 255;
                }
            }
            Some(ColorPlane::Rgba16F(halves)) => {
                for alpha in Rc::make_mut(halves).iter_mut().skip(3).step_by(4) {
                    *alpha = F16_ONE;
                }
                self.clean.invalidate_color0();
            }
            Some(ColorPlane::Rgba32F(floats)) => {
                for alpha in Rc::make_mut(floats).iter_mut().skip(3).step_by(4) {
                    *alpha = 1.0;
                }
                self.clean.invalidate_color0();
            }
            None => {}
        }
        self.mark_frame_dirty_all();
    }

    /// Forces the primary plane's alpha opaque inside a top-down `rect`, for `alpha: false` blits.
    pub fn force_opaque_alpha_rect(&mut self, rect: Rect) {
        let width = self.width;
        let height = self.height;
        if !rect_fits_plane(width, height, rect) {
            return;
        }
        let Some(plane) = self.colors.first_mut().and_then(Option::as_mut) else {
            return;
        };
        match plane {
            ColorPlane::Rgba8(bytes) => {
                for y in rect.y..rect.y + rect.h {
                    let (start, end) = row_span(width, rect, y, 4);
                    let Some(row) = bytes.get_mut(start..end) else {
                        continue;
                    };
                    fill_alpha_255(row);
                }
            }
            ColorPlane::Rgba16F(halves) => {
                Self::force_opaque_alpha_rect_f16(Rc::make_mut(halves).as_mut_slice(), width, rect);
            }
            ColorPlane::Rgba32F(floats) => {
                Self::force_opaque_alpha_rect_f32(Rc::make_mut(floats).as_mut_slice(), width, rect);
            }
        }
        // Only part of the plane changed, so no whole-tile clear value survives.
        self.clean.invalidate_color0();
        self.mark_frame_dirty(rect);
    }

    /// Forces the alpha of every RGBA16F pixel inside `rect` to 1.0.
    #[inline(never)]
    fn force_opaque_alpha_rect_f16(halves: &mut [u16], width: u32, rect: Rect) {
        for y in rect.y..rect.y + rect.h {
            let (start, end) = row_span(width, rect, y, 4);
            let Some(row) = halves.get_mut(start..end) else {
                continue;
            };
            for px in row.chunks_exact_mut(4) {
                if let Some(alpha) = px.get_mut(3) {
                    *alpha = F16_ONE;
                }
            }
        }
    }

    /// Forces the alpha of every RGBA32F pixel inside `rect` to 1.0.
    #[inline(never)]
    fn force_opaque_alpha_rect_f32(floats: &mut [f32], width: u32, rect: Rect) {
        for y in rect.y..rect.y + rect.h {
            let (start, end) = row_span(width, rect, y, 4);
            let Some(row) = floats.get_mut(start..end) else {
                continue;
            };
            for px in row.chunks_exact_mut(4) {
                if let Some(alpha) = px.get_mut(3) {
                    *alpha = 1.0;
                }
            }
        }
    }

    /// Converts a WebGL bottom-left scissor rect to a clamped top-down pixel rect.
    pub fn gl_scissor_to_topdown(&self, scissor: Option<Rect>) -> Rect {
        let full = Rect {
            x: 0,
            y: 0,
            w: self.width as i32,
            h: self.height as i32,
        };
        let Some(s) = scissor else { return full };
        if s.is_empty() {
            return Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            };
        }
        let w = self.width as i64;
        let h = self.height as i64;
        let gx0 = s.x as i64;
        let gx1 = gx0 + s.w as i64;
        let gy0 = s.y as i64;
        let gy1 = gy0 + s.h as i64;
        // GL y grows upward; top-down rows grow downward from `height`.
        let ty0 = h - gy1;
        let ty1 = h - gy0;
        let x0 = gx0.clamp(0, w);
        let x1 = gx1.clamp(0, w);
        let y0 = ty0.clamp(0, h);
        let y1 = ty1.clamp(0, h);
        Rect {
            x: x0 as i32,
            y: y0 as i32,
            w: (x1 - x0).max(0) as i32,
            h: (y1 - y0).max(0) as i32,
        }
    }

    /// Primary color plane as RGBA8 bytes, when slot 0 is an 8-bit plane.
    pub fn primary_rgba8(&self) -> Option<&[u8]> {
        match self.colors[0].as_ref()? {
            ColorPlane::Rgba8(v) => Some(v.as_bytes()),
            ColorPlane::Rgba16F(_) | ColorPlane::Rgba32F(_) => None,
        }
    }

    /// Copies only the source rect into a scratch target so a same-target blit cannot alias.
    pub fn snapshot_rect(
        &self,
        attachment: usize,
        src_gl_rect: [i32; 4],
    ) -> Option<(Self, [i32; 4])> {
        let plane = self.colors.get(attachment)?.as_ref()?;
        let region = dst_topdown_region(self.width, self.height, src_gl_rect);
        if region.is_empty() {
            return None;
        }
        let bw = region.w as u32;
        let bh = region.h as u32;
        let mut temp = Self::with_colors(bw, bh, &[plane.format()], false, false).ok()?;
        let src_gl = [
            region.x,
            self.height as i32 - (region.y + region.h),
            region.w,
            region.h,
        ];
        temp.blit_color_from(
            self,
            attachment,
            0,
            src_gl,
            [0, 0, region.w, region.h],
            false,
            None,
        );
        let translated = [
            src_gl_rect[0] - src_gl[0],
            src_gl_rect[1] - src_gl[1],
            src_gl_rect[2],
            src_gl_rect[3],
        ];
        Some((temp, translated))
    }

    /// Bytes a `snapshot_rect` of `src_gl_rect` would allocate after clamping to the plane.
    pub fn snapshot_byte_size(&self, attachment: usize, src_gl_rect: [i32; 4]) -> Option<usize> {
        let plane = self.colors.get(attachment)?.as_ref()?;
        let region = dst_topdown_region(self.width, self.height, src_gl_rect);
        if region.is_empty() {
            return None;
        }
        let texels = (region.w as usize).saturating_mul(region.h as usize);
        Some(texels.saturating_mul(plane.format().bytes_per_pixel()))
    }
}
