// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct KSC0 v19 scene encoder implementing [`crate::PaintSink`].

use ks_dom::NodeId;
use ks_layout::geometry::PhysicalRect;

use crate::{
    BlendModeKind, BoxShadowParams, ClipShape, FilterOp, PaintGlyphRun, PaintPartKind, PaintSink,
    Rgba8,
};

macro_rules! wire_consts {
    ($($name:ident: $ty:ty = $value:expr),* $(,)?) => {
        $(pub const $name: $ty = $value;)*
    };
}
wire_consts! {
    HEADER_MAGIC: [u8; 4] = *b"KSC0", WIRE_VERSION: u32 = 19, HEADER_SIZE: usize = 40,
    TAG_PUSH_LAYER: u8 = 0x01, TAG_PUSH_CLIP_LAYER: u8 = 0x02, TAG_POP_LAYER: u8 = 0x03,
    TAG_FILL: u8 = 0x04, TAG_STROKE: u8 = 0x05, TAG_GLYPH_RUN: u8 = 0x06,
    TAG_BOX_SHADOW: u8 = 0x07, TAG_PART: u8 = 0x09, TAG_RECT_CLIP: u8 = 0x0d,
    TAG_BACKDROP_FILTER: u8 = 0x0f, TAG_GLYPH_RUN_COMPACT: u8 = 0x10, TAG_SCENE_META: u8 = 0x11,
    PAINT_SOLID: u8 = 0x00, PAINT_GRADIENT: u8 = 0x01, PAINT_IMAGE: u8 = 0x02,
    PAINT_SAME_AS_PREV: u8 = 0x04,
    SCENE_FLAG_HAS_NON_SOURCE_OVER: u32 = 1 << 0, SCENE_FLAG_HAS_FILTER: u32 = 1 << 1,
    SCENE_FLAG_OPAQUE_BG: u32 = 1 << 2, SCENE_FLAG_UNBALANCED: u32 = 1 << 3,
    FILTER_GAUSSIAN_BLUR: u8 = 0x00, FILTER_COLOR_MATRIX: u8 = 0x01,
    FILTER_DROP_SHADOW: u8 = 0x02,
    PATH_PREC_RECT_Q3: u8 = 0x02, PATH_PREC_RECT_F32: u8 = 0x03,
    TXFORM_IDENTITY: u8 = 0x00, TXFORM_FULL: u8 = 0x02,
}

macro_rules! wf {
    ($s:expr, $($v:expr),* $(,)?) => { $( $s.w_f32($v); )* };
}
macro_rules! wq {
    ($s:expr, $($v:expr),* $(,)?) => { $(
        $s.w_i16(($v * Q3_UNITS_PER_PIXEL).round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16);
    )* };
}
macro_rules! byte_writers {
    ($($name:ident($ty:ty)),* $(,)?) => {
        $(fn $name(&mut self, v: $ty) {
            self.buf.extend_from_slice(&v.to_le_bytes());
        })*
    };
}
macro_rules! pop_method {
    ($name:ident) => {
        fn $name(&mut self) {
            self.pop_layer_op();
        }
    };
}

const Q3_UNITS_PER_PIXEL: f32 = 8.0;
const Q3_MAX_ABS: f32 = 4095.875;
const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const IDENTITY_F32: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const COMPOSE_SRC_OVER: u16 = 3;
const META_SLOT_BYTES: usize = 5;
const DEFAULT_MITER_LIMIT: f32 = 4.0;
const EDGE_MODE_DUPLICATE: u8 = 0;

/// Reusable KSC0 v19 encoder with an in-place header and scene-meta slot.
pub struct Ksc0Sink {
    buf: Vec<u8>,
    viewport_w: u32,
    viewport_h: u32,
    scroll_x: u32,
    scroll_y: u32,
    band_y: u32,
    band_h: u32,
    op_count: u32,
    layer_depth: u32,
    scene_flags: u32,
    emit_parts: bool,
    transforms: Vec<[f64; 6]>,
    prev_solid_color: Option<Rgba8>,
}

impl Ksc0Sink {
    pub fn new(viewport_w: u32, viewport_h: u32, emit_parts: bool) -> Self {
        let mut sink = Self {
            buf: Vec::with_capacity(HEADER_SIZE + META_SLOT_BYTES + 4096),
            viewport_w: 0,
            viewport_h: 0,
            scroll_x: 0,
            scroll_y: 0,
            band_y: 0,
            band_h: 0,
            op_count: 0,
            layer_depth: 0,
            scene_flags: 0,
            emit_parts,
            transforms: Vec::with_capacity(8),
            prev_solid_color: None,
        };
        sink.reset(viewport_w, viewport_h);
        sink
    }

    pub fn reset(&mut self, viewport_w: u32, viewport_h: u32) {
        (self.viewport_w, self.viewport_h) = (viewport_w, viewport_h);
        self.buf.clear();
        self.buf.resize(HEADER_SIZE, 0);
        self.buf.push(TAG_SCENE_META);
        self.buf.extend_from_slice(&0u32.to_le_bytes());
        (self.scroll_x, self.scroll_y, self.band_y, self.band_h) = (0, 0, 0, 0);
        (self.op_count, self.layer_depth, self.scene_flags) = (0, 0, 0);
        self.transforms.clear();
        self.transforms.push(IDENTITY);
        self.prev_solid_color = None;
    }

    pub fn set_scroll(&mut self, scroll_x: u32, scroll_y: u32) {
        (self.scroll_x, self.scroll_y) = (scroll_x, scroll_y);
    }

    pub fn set_render_band(&mut self, band_y: u32, band_h: u32) {
        (self.band_y, self.band_h) = (band_y, band_h);
    }

    pub fn finish(&mut self) -> &[u8] {
        self.patch_header();
        &self.buf
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        self.patch_header();
        self.buf
    }

    pub fn op_count(&self) -> u32 {
        self.op_count
    }

    pub fn scene_flags(&self) -> u32 {
        self.scene_flags | (SCENE_FLAG_UNBALANCED * u32::from(self.layer_depth > 0))
    }

    pub fn current_transform(&self) -> [f64; 6] {
        *self.transforms.last().unwrap_or(&IDENTITY)
    }

    fn patch_header(&mut self) {
        let flags = self.scene_flags();
        self.buf[0..4].copy_from_slice(&HEADER_MAGIC);
        self.buf[4..8].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        self.buf[8..12].copy_from_slice(&self.viewport_w.to_le_bytes());
        self.buf[12..16].copy_from_slice(&self.viewport_h.to_le_bytes());
        self.buf[16..20].copy_from_slice(&self.scroll_x.to_le_bytes());
        self.buf[20..24].copy_from_slice(&self.scroll_y.to_le_bytes());
        self.buf[24..28].copy_from_slice(&self.op_count.to_le_bytes());
        self.buf[28..32].copy_from_slice(&0u32.to_le_bytes());
        self.buf[32..36].copy_from_slice(&self.band_y.to_le_bytes());
        self.buf[36..40].copy_from_slice(&self.band_h.to_le_bytes());
        self.buf[HEADER_SIZE] = TAG_SCENE_META;
        self.buf[HEADER_SIZE + 1..HEADER_SIZE + META_SLOT_BYTES]
            .copy_from_slice(&flags.to_le_bytes());
    }

    fn w_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn tag(&mut self, tag: u8) {
        self.buf.push(tag);
        self.op_count += 1;
    }

    fn w_rect_coords(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if fits_q3(x0) && fits_q3(y0) && fits_q3(x1) && fits_q3(y1) {
            self.w_u8(PATH_PREC_RECT_Q3);
            wq!(self, x0, y0, x1, y1);
        } else {
            self.w_u8(PATH_PREC_RECT_F32);
            wf!(self, x0, y0, x1, y1);
        }
    }

    fn w_clip_path(&mut self, clip: ClipShape) {
        let rect = match clip {
            ClipShape::Rect(rect) | ClipShape::RoundedRect { rect, .. } => rect,
        };
        self.w_rect_coords(rect.x, rect.y, rect.x + rect.width, rect.y + rect.height);
    }

    fn w_current_transform(&mut self) {
        let f = self.current_transform().map(|v| v as f32);
        self.w_transform_coeffs(f);
    }

    fn w_transform_coeffs(&mut self, f: [f32; 6]) {
        if f == IDENTITY_F32 {
            self.w_u8(TXFORM_IDENTITY);
        } else {
            self.w_u8(TXFORM_FULL);
            for v in f {
                self.w_f32(v);
            }
        }
    }

    fn w_solid_paint(&mut self, color: Rgba8) {
        if self.prev_solid_color == Some(color) {
            self.w_u8(PAINT_SAME_AS_PREV);
            return;
        }
        self.w_u8(PAINT_SOLID);
        self.buf.extend_from_slice(&color.0);
        self.prev_solid_color = Some(color);
    }

    fn begin_fill_op(&mut self) {
        self.tag(TAG_FILL);
        self.w_u8(0);
        self.w_current_transform();
        self.w_u8(0);
    }

    fn begin_layer(&mut self, blend: BlendModeKind, alpha: f32) {
        const MIX: [u8; 8] = [0, 1, 2, 3, 4, 5, 10, 11];
        self.tag(TAG_PUSH_LAYER);
        let packed = u16::from(MIX[blend as usize]) | (COMPOSE_SRC_OVER << 8);
        self.w_u16(packed);
        self.w_f32(alpha);
    }

    fn w_backdrop_filter(&mut self, filters: &[FilterOp]) {
        if filters.is_empty() || filters.len() > usize::from(u8::MAX) {
            return;
        }
        self.buf.push(TAG_BACKDROP_FILTER);
        self.w_u8(filters.len() as u8);
        filters.iter().for_each(|op| self.w_filter_op(*op));
        self.scene_flags |= SCENE_FLAG_HAS_FILTER;
    }

    fn w_filter_op(&mut self, op: FilterOp) {
        match op {
            FilterOp::GaussianBlur(sigma) => {
                self.w_u8(FILTER_GAUSSIAN_BLUR);
                wf!(self, sigma);
                self.w_u8(EDGE_MODE_DUPLICATE);
            }
            FilterOp::ColorMatrix(matrix) => {
                self.w_u8(FILTER_COLOR_MATRIX);
                matrix.into_iter().for_each(|v| self.w_f32(v));
            }
            FilterOp::DropShadow {
                dx,
                dy,
                blur,
                color,
            } => {
                self.w_u8(FILTER_DROP_SHADOW);
                wf!(self, dx, dy, blur * 0.5);
                color
                    .0
                    .into_iter()
                    .for_each(|c| self.w_f32(f32::from(c) / 255.0));
                self.w_u8(EDGE_MODE_DUPLICATE);
            }
        }
    }

    fn pop_layer_op(&mut self) {
        self.tag(TAG_POP_LAYER);
        if self.layer_depth == 0 {
            self.scene_flags |= SCENE_FLAG_UNBALANCED;
        }
        self.layer_depth = self.layer_depth.saturating_sub(1);
    }
}

impl Ksc0Sink {
    byte_writers!(w_u16(u16), w_u32(u32), w_u64(u64), w_i16(i16), w_f32(f32));
}

impl PaintSink for Ksc0Sink {
    fn push_transform(&mut self, matrix: [f64; 6]) {
        let combined = multiply(self.current_transform(), matrix);
        self.transforms.push(combined);
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }

    fn push_clip(&mut self, clip: ClipShape) {
        if matches!(clip, ClipShape::Rect(_)) {
            self.buf.push(TAG_RECT_CLIP);
        }
        self.tag(TAG_PUSH_CLIP_LAYER);
        self.w_current_transform();
        self.w_clip_path(clip);
        self.layer_depth += 1;
    }

    pop_method!(pop_clip);

    fn push_opacity(&mut self, alpha: f32) {
        self.begin_layer(BlendModeKind::Normal, alpha);
        self.w_transform_coeffs(IDENTITY_F32);
        self.w_rect_coords(0.0, 0.0, self.viewport_w as f32, self.viewport_h as f32);
        self.layer_depth += 1;
    }

    pop_method!(pop_opacity);

    fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, clip: Option<ClipShape>) {
        if blend != BlendModeKind::Normal {
            self.scene_flags |= SCENE_FLAG_HAS_NON_SOURCE_OVER;
        }
        self.begin_layer(blend, alpha);
        if let Some(shape) = clip {
            self.w_current_transform();
            self.w_clip_path(shape);
        } else {
            self.w_transform_coeffs(IDENTITY_F32);
            self.w_rect_coords(0.0, 0.0, self.viewport_w as f32, self.viewport_h as f32);
        }
        self.layer_depth += 1;
    }

    pop_method!(pop_layer);

    fn push_backdrop_filter(&mut self, clip: ClipShape, filters: &[FilterOp]) {
        self.w_backdrop_filter(filters);
        self.begin_layer(BlendModeKind::Normal, 1.0);
        self.w_current_transform();
        self.w_clip_path(clip);
        self.layer_depth += 1;
    }

    pop_method!(pop_backdrop_filter);

    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
        self.begin_fill_op();
        self.w_solid_paint(color);
        self.w_rect_coords(rect.x, rect.y, rect.x + rect.width, rect.y + rect.height);
    }

    fn stroke_rect(&mut self, rect: PhysicalRect, width: f32, color: Rgba8) {
        self.tag(TAG_STROKE);
        wf!(self, width, DEFAULT_MITER_LIMIT);
        self.buf.extend_from_slice(&[0; 7]);
        self.w_current_transform();
        self.w_u8(0);
        self.w_solid_paint(color);
        self.w_rect_coords(rect.x, rect.y, rect.x + rect.width, rect.y + rect.height);
    }

    fn draw_box_shadow(&mut self, shadow: BoxShadowParams) {
        self.tag(TAG_BOX_SHADOW);
        self.w_current_transform();
        let r = shadow.rect;
        wf!(self, r.x, r.y, r.x + r.width, r.y + r.height);
        for radius in shadow.radii {
            wf!(self, radius, radius);
        }
        wf!(self, shadow.offset_x, shadow.offset_y);
        wf!(self, shadow.spread_radius, shadow.blur_radius * 0.5);
        self.buf.extend_from_slice(&shadow.color.0);
        self.w_u8(if shadow.inset { 2 } else { 0 });
    }

    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        let Some(first) = run.glyphs.first() else {
            return;
        };
        let first_y = first.y.to_bits();
        let compact = run
            .glyphs
            .iter()
            .all(|g| g.glyph_id <= u32::from(u16::MAX) && g.y.to_bits() == first_y);
        self.tag(if compact {
            TAG_GLYPH_RUN_COMPACT
        } else {
            TAG_GLYPH_RUN
        });
        self.w_u32(run.font_id);
        self.w_f32(run.font_size_px);
        self.w_u16(0);
        self.w_current_transform();
        self.w_solid_paint(run.color);
        let count = u32::try_from(run.glyphs.len()).unwrap_or(u32::MAX);
        if compact {
            self.w_f32(first.y);
            self.w_u32(count);
            for g in run.glyphs {
                self.w_u16(g.glyph_id as u16);
                self.w_f32(g.x);
            }
            return;
        }
        self.w_u32(count);
        for g in run.glyphs {
            self.w_u32(g.glyph_id);
            self.w_f32(g.x);
            self.w_f32(g.y);
        }
    }

    fn draw_image_ref(&mut self, rect: PhysicalRect, image_hash: u64) {
        self.begin_fill_op();
        self.prev_solid_color = None;
        self.w_u8(PAINT_IMAGE);
        self.w_u64(image_hash);
        self.w_rect_coords(rect.x, rect.y, rect.x + rect.width, rect.y + rect.height);
    }

    fn begin_part(&mut self, node: NodeId, part: PaintPartKind) {
        if !self.emit_parts {
            return;
        }
        self.buf.push(TAG_PART);
        self.w_u8(1);
        self.w_u64(u64::from(node.index()));
        self.w_u8(part as u8);
    }

    fn end_part(&mut self) {
        if !self.emit_parts {
            return;
        }
        self.buf.push(TAG_PART);
        self.w_u8(0);
    }
}

fn multiply(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn fits_q3(v: f32) -> bool {
    v.is_finite() && (-Q3_MAX_ABS..=Q3_MAX_ABS).contains(&v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PaintGlyph;

    const OPS_OFFSET: usize = HEADER_SIZE + META_SLOT_BYTES;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }

    fn glyph(id: u32, x: f32, y: f32) -> PaintGlyph {
        PaintGlyph {
            glyph_id: id,
            x,
            y,
            source_start: 0,
            source_end: 0,
        }
    }

    fn read_u32(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32 slice"))
    }

    fn flags_of(sink: &mut Ksc0Sink) -> u32 {
        read_u32(sink.finish(), HEADER_SIZE + 1)
    }

    fn run(glyphs: &[PaintGlyph]) -> PaintGlyphRun<'_> {
        PaintGlyphRun {
            font_id: 7,
            font_size_px: 16.0,
            color: Rgba8::BLACK,
            baseline_y: 12.0,
            is_vertical: false,
            glyphs,
        }
    }

    macro_rules! header_words {
        ($bytes:expr, $($off:expr => $want:expr),* $(,)?) => {
            $(assert_eq!(read_u32($bytes, $off), $want);)*
        };
    }
    macro_rules! check_flags {
        ($sink:expr, $($flag:expr => $on:expr),* $(,)?) => {
            let flags = flags_of($sink);
            $(assert_eq!(flags & $flag != 0, $on);)*
        };
    }

    #[test]
    fn header_encodes_v19_fields() {
        let mut sink = Ksc0Sink::new(1280, 720, true);
        sink.set_scroll(12, 34);
        sink.set_render_band(200, 300);
        sink.fill_rect(rect(0.0, 0.0, 10.0, 10.0), Rgba8::WHITE);
        let bytes = sink.finish();
        assert_eq!(&bytes[0..4], b"KSC0");
        header_words!(bytes, 4 => 19, 8 => 1280, 12 => 720, 16 => 12, 20 => 34);
        header_words!(bytes, 24 => 1, 28 => 0, 32 => 200, 36 => 300);
        assert_eq!(bytes[HEADER_SIZE], TAG_SCENE_META);
        assert_eq!(sink.op_count(), 1);
    }

    #[test]
    fn same_as_prev_dedups_consecutive_solid_fills() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        let start = sink.finish().len();
        sink.fill_rect(rect(0.0, 0.0, 10.0, 10.0), Rgba8::WHITE);
        let after_first = sink.finish().len();
        let first_len = after_first - start;
        sink.fill_rect(rect(20.0, 0.0, 10.0, 10.0), Rgba8::WHITE);
        let second_len = sink.finish().len() - after_first;
        assert!(second_len < first_len);
        let bytes = sink.finish();
        assert_eq!(bytes[OPS_OFFSET + 4], PAINT_SOLID);
        assert_eq!(bytes[OPS_OFFSET + first_len + 4], PAINT_SAME_AS_PREV);
    }

    #[test]
    fn rect_clip_emits_rect_clip_marker_first() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.push_clip(ClipShape::Rect(rect(1.0, 2.0, 30.0, 40.0)));
        sink.pop_clip();
        let bytes = sink.finish();
        assert_eq!(bytes[OPS_OFFSET], TAG_RECT_CLIP);
        assert_eq!(bytes[OPS_OFFSET + 1], TAG_PUSH_CLIP_LAYER);
    }

    #[test]
    fn compact_glyph_run_used_for_u16_glyphs_on_one_baseline() {
        let glyphs = [glyph(1, 0.0, 12.0), glyph(2, 8.0, 12.0)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_glyph_run(run(&glyphs));
        assert_eq!(sink.finish()[OPS_OFFSET], TAG_GLYPH_RUN_COMPACT);
        let large = [glyph(70_000, 0.0, 12.0)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_glyph_run(run(&large));
        assert_eq!(sink.finish()[OPS_OFFSET], TAG_GLYPH_RUN);
    }

    #[test]
    fn scene_flags_track_blend_filter_and_unbalanced_layers() {
        let mut balanced = Ksc0Sink::new(100, 100, false);
        balanced.push_layer(BlendModeKind::Multiply, 0.5, None);
        balanced.push_backdrop_filter(
            ClipShape::Rect(rect(0.0, 0.0, 10.0, 10.0)),
            &[FilterOp::GaussianBlur(2.0)],
        );
        balanced.pop_backdrop_filter();
        balanced.pop_layer();
        check_flags!(&mut balanced, SCENE_FLAG_HAS_NON_SOURCE_OVER => true,
            SCENE_FLAG_HAS_FILTER => true, SCENE_FLAG_UNBALANCED => false);
        let mut unbalanced = Ksc0Sink::new(100, 100, false);
        unbalanced.push_layer(BlendModeKind::Screen, 1.0, None);
        check_flags!(&mut unbalanced, SCENE_FLAG_UNBALANCED => true,
            SCENE_FLAG_HAS_NON_SOURCE_OVER => true, SCENE_FLAG_HAS_FILTER => false);
        let mut underflow = Ksc0Sink::new(100, 100, false);
        underflow.pop_layer();
        assert_ne!(flags_of(&mut underflow) & SCENE_FLAG_UNBALANCED, 0);
    }

    #[test]
    fn reset_reuses_buffer_capacity() {
        let mut sink = Ksc0Sink::new(800, 600, true);
        for i in 0..64u8 {
            let color = Rgba8::new(i, 0, 0, 255);
            sink.fill_rect(rect(f32::from(i), 0.0, 10.0, 10.0), color);
        }
        sink.finish();
        let capacity = sink.buf.capacity();
        let ptr = sink.buf.as_ptr();
        sink.reset(800, 600);
        assert_eq!((sink.buf.capacity(), sink.buf.as_ptr()), (capacity, ptr));
        assert_eq!(sink.op_count(), 0);
        assert_eq!(sink.scene_flags(), 0);
        sink.fill_rect(rect(0.0, 0.0, 10.0, 10.0), Rgba8::WHITE);
        sink.finish();
        assert_eq!((sink.buf.capacity(), sink.buf.as_ptr()), (capacity, ptr));
    }
}
