// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Encodes the KSC0 paint stream consumed by `scene_decode`.
//! `finish_framed` writes its header and image/font resources. The encoder and
//! decoder share wire constants, with round-trip tests checking their agreement.
//! KSC0 is co-versioned with its decoder, not a stable public format. Integers are LE.

use std::collections::HashMap;
use std::sync::Arc;

use anyrender::{
    AntiAliasing, BoxShadowKind, Glyph as AnyGlyph, MaskMode, NonUniformRoundedRect,
    NormalizedCoord, Paint, PaintRef, RenderContext,
};
use kurbo::{Affine, PathEl, Shape, Stroke, Vec2};
use peniko::{color::Rgba8, BlendMode, Blob, Color, Fill as PenikoFill, StyleRef};

const OP_PUSH_LAYER: usize = 0;
const OP_PUSH_CLIP_LAYER: usize = 1;
const OP_POP_LAYER: usize = 2;
const OP_FILL: usize = 3;
const OP_STROKE: usize = 4;
const OP_GLYPH_RUN: usize = 5;
const OP_BOX_SHADOW: usize = 6;

const OP_KIND_COUNT: usize = 7;

const MAX_RAW_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MIN_WEBP_IMAGE_BYTES: usize = 4096;
// Below this size one pass over the pixels costs more than the bytes it would save.
const MIN_QOI_IMAGE_BYTES: usize = 16 * 1024;

pub const HEADER_MAGIC: [u8; 4] = *b"KSC0";
/// Bump on any wire change; the decoder and the CLI's rasterizer manifest require an exact match.
pub const WIRE_VERSION: u32 = 19;
/// u32 fields after magic: version, viewport w/h, scroll x/y, op count (informational, excludes
/// `Part`, `GlyphText`, and `SceneMeta`), resource offset (0 = none, else ends the op stream),
/// render-band top y and height.
pub const HEADER_SIZE: usize = 40;

// Op tags. Each op lists its fields in the order `write_*` emits them; `Part` brackets
// semantic boxes (node ID u64, part code u8) for hit testing and is omitted in replay mode.
// `GlyphText` precedes a glyph run only in PDF scenes: text length u32, UTF-8 text, glyph
// count u32, then per glyph a [start u32][end u32] byte range of that text.
pub(crate) const TAG_PUSH_LAYER: u8 = 0x01;
pub(crate) const TAG_PUSH_CLIP_LAYER: u8 = 0x02;
pub(crate) const TAG_POP_LAYER: u8 = 0x03;
pub(crate) const TAG_FILL: u8 = 0x04;
pub(crate) const TAG_STROKE: u8 = 0x05;
pub(crate) const TAG_GLYPH_RUN: u8 = 0x06;
pub(crate) const TAG_BOX_SHADOW: u8 = 0x07;
pub(crate) const TAG_TEXT_RUN: u8 = 0x08;
pub(crate) const TAG_PART: u8 = 0x09;
pub(crate) const TAG_GLYPH_TEXT: u8 = 0x0a;
pub(crate) const TAG_PUSH_MASK_LAYER: u8 = 0x0b;
/// No payload: the fill or stroke that follows is drawn without anti-aliasing.
pub(crate) const TAG_ALIASED: u8 = 0x0c;
/// No payload: the next clip or mask layer clips to a rectangle, which backends clip without
/// isolating a layer.
pub(crate) const TAG_RECT_CLIP: u8 = 0x0d;
pub(crate) const TAG_LAYER_FILTER: u8 = 0x0e;
pub(crate) const TAG_BACKDROP_FILTER: u8 = 0x0f;
/// Compact glyph run: same header as `TAG_GLYPH_RUN` followed by shared `baseline_y: f32`,
/// `n: u32`, and `n` pairs of `(glyph_id: u16, x: f32)`.
pub(crate) const TAG_GLYPH_RUN_COMPACT: u8 = 0x10;
/// Untracked leading metadata op: `[flags: u32]` summarizing scene composition so replay can
/// skip the pre-scan pass when no non-SourceOver compositing is present.
pub(crate) const TAG_SCENE_META: u8 = 0x11;
pub(crate) const SCENE_FLAG_HAS_NON_SOURCE_OVER: u32 = 1 << 0;
pub(crate) const SCENE_FLAG_HAS_FILTER: u32 = 1 << 1;
pub(crate) const SCENE_FLAG_OPAQUE_BG: u32 = 1 << 2;
pub(crate) const SCENE_FLAG_UNBALANCED: u32 = 1 << 3;
pub(crate) const GLYPH_TEXT_RANGE_BYTES: usize = 8;

pub(crate) const FILTER_GAUSSIAN_BLUR: u8 = 0x00;
pub(crate) const FILTER_COLOR_MATRIX: u8 = 0x01;
pub(crate) const FILTER_DROP_SHADOW: u8 = 0x02;

// Paint tags: solid is RGBA8, image is a content hash u64, gradient has kind, extend, color
// space, hue and alpha bytes, geometry, then u16 stops of 21 bytes. Pattern carries a tile rect
// and an embedded op stream. SAME_AS_PREV reuses the previous paint decoded in this stream.
pub(crate) const PAINT_SOLID: u8 = 0x00;
pub(crate) const PAINT_GRADIENT: u8 = 0x01;
pub(crate) const PAINT_IMAGE: u8 = 0x02;
pub(crate) const PAINT_PATTERN: u8 = 0x03;
pub(crate) const PAINT_SAME_AS_PREV: u8 = 0x04;

pub(crate) const PATH_MOVE: u8 = 0x00;
pub(crate) const PATH_LINE: u8 = 0x01;
pub(crate) const PATH_QUAD: u8 = 0x02;
pub(crate) const PATH_CURVE: u8 = 0x03;
pub(crate) const PATH_CLOSE: u8 = 0x04;
const PATH_END: u8 = 0xff;

// Paths are either `[PATH_PREC_Q3|F32][elements][PATH_END]` or a fixed-size axis-aligned rect
// `[PATH_PREC_RECT_Q3][x0,y0,x1,y1: i16]` (9 B) / `[PATH_PREC_RECT_F32][x0,y0,x1,y1: f32]` (17 B).
pub(crate) const PATH_PREC_Q3: u8 = 0x00;
pub(crate) const PATH_PREC_F32: u8 = 0x01;
pub(crate) const PATH_PREC_RECT_Q3: u8 = 0x02;
pub(crate) const PATH_PREC_RECT_F32: u8 = 0x03;

// Op transform modes. SAME_AS_PREV reuses the last op transform and is invalid before the first;
// the decoder resets that state per scene. Fill and stroke carry a separate brush transform.
pub(crate) const TXFORM_IDENTITY: u8 = 0x00;
pub(crate) const TXFORM_SAME_AS_PREV: u8 = 0x01;
pub(crate) const TXFORM_FULL: u8 = 0x02;
pub(crate) const TXFORM_TRANSLATE_Q3: u8 = 0x03;
pub(crate) const TXFORM_TRANSLATE_F32: u8 = 0x04;
pub(crate) const Q3_UNITS_PER_PIXEL: f32 = 8.0;
pub(crate) const Q3_PIXELS_PER_UNIT: f32 = 0.125;
const Q3_MAX_ABS: f32 = 4095.875;
pub const PATH_END_TAG: u8 = PATH_END;

#[inline]
fn fits_q3(v: f32) -> bool {
    v.is_finite() && (-Q3_MAX_ABS..=Q3_MAX_ABS).contains(&v)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FontKey {
    blob_ptr: usize,
    face_index: u32,
    coord_sig: u64,
    coord_len: u32,
}

impl FontKey {
    fn new(blob_ptr: usize, face_index: u32, coords: &[NormalizedCoord]) -> Self {
        let mut coord_sig = 0u64;
        for c in coords {
            coord_sig = (coord_sig.rotate_left(5) ^ *c as u16 as u64).wrapping_mul(0x100000001b3);
        }
        Self {
            blob_ptr,
            face_index,
            coord_sig,
            coord_len: coords.len() as u32,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ImageInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) wire_bytes: Blob<u8>,
    pub(crate) format: u8,
    pub(crate) needed_w: u32,
    pub(crate) needed_h: u32,
}

#[derive(Clone, Copy, Debug)]
struct FontMeta {
    upem: u16,
    stable_hash: u64,
    blob_hash: u64,
    face_index: u32,
}

// Kinds in the on-demand RBI resource batch, which are distinct from the KSC0 table kinds below.
// The engine parses the batch layout in `packages/engine/src/rbi-protocol.ts`.
pub const RBI_RESOURCE_KIND_GLYPH: u8 = 0;
pub const RBI_RESOURCE_KIND_FONT_METRICS: u8 = 1;
pub const RBI_RESOURCE_KIND_IMAGE: u8 = 2;
pub const RBI_RESOURCE_KIND_FONT_DATA: u8 = 3;
pub const FONT_DATA_REF_BLOB: u8 = 0;
pub const FONT_DATA_REF_ASSET: u8 = 1;

pub const IMAGE_FORMAT_ENGINE_REF: u8 = 3;
/// Inline QOI payload: lossless RGBA8, decoded by the scene reader.
pub(crate) const IMAGE_FORMAT_QOI: u8 = 4;
/// Inline 2x2 quad-dedup payload: SIMD-friendly lossless RGBA8 for local replay.
pub(crate) const IMAGE_FORMAT_QUAD2X2: u8 = 5;
// Internal markers for raw inline RGBA awaiting encoding in `finish_framed`; never on the wire.
const IMAGE_FORMAT_QOI_PENDING: u8 = 0x7f;
const IMAGE_FORMAT_QUAD2X2_PENDING: u8 = 0x7e;
const QUAD2X2_HEADER_BYTES: usize = 12;

// Reserve bit 63 for engine keys; peniko Blob IDs count upward from zero.
pub(crate) const ENGINE_KEY_MARKER: u64 = 1u64 << 63;

// KSC0 resource-table kinds. Glyph outlines travel only through the RBI batch; the decoder skips
// unknown kinds by payload length.
pub(crate) const RES_KIND_IMAGE: u8 = 0;
pub(crate) const RES_KIND_GLYPH_OUTLINE: u8 = 1;
pub(crate) const RES_KIND_FONT_METADATA: u8 = 2;

// [hash u64][width u32][height u32][kind u8][format u8][reserved 2][payload length u32].
const RESOURCE_ENTRY_HEADER_BYTES: usize = 24;
const RESOURCE_ENTRY_RESERVED_BYTES: usize = 2;
pub(crate) const SCENE_RESOURCE_COUNT_BYTES: usize = 4;
pub(crate) const IMAGE_REF_HINT_BYTES: usize = 8;
pub(crate) const FONT_METADATA_HASH_BYTES: usize = 8;
// [stable font hash u64][blob hash u64][face index u32]. Only the stable hash covers variation
// coordinates; the entry's hash field is the font ID and its height is units per em.
pub(crate) const FONT_METADATA_BYTES: usize = 20;
const FONT_METRICS_HEADER_BYTES: usize = 8;
const FONT_CMAP_ENTRY_BYTES: usize = 6;
const FONT_GLYPH_ADVANCE_BYTES: usize = 2;

pub(crate) const MAX_PATTERN_DEPTH: u8 = 16;

pub struct RecordingScene {
    buf: Vec<u8>,
    op_count: u32,
    op_counts: [u32; OP_KIND_COUNT],
    glyph_run_count: u32,
    glyph_count: u64,
    fonts: Vec<(FontKey, FontMeta)>,
    images: HashMap<u64, ImageInfo>,
    image_rgba_bytes_total: usize,
    glyph_outlines: HashMap<(u32, u32), Vec<u8>>,
    glyph_seen: GlyphSeen,
    font_bytes: HashMap<u64, (Blob<u8>, u32)>,
    font_tables: FontTableCache,
    glyph_scratch: Vec<AnyGlyph>,
    text_scratch: String,
    depth: u32,
    max_depth: u32,
    dropped_paths: u32,
    viewport_w: u32,
    viewport_h: u32,
    scroll_x: u32,
    scroll_y: u32,
    render_top_y: u32,
    render_h: u32,
    last_transform: Option<[f32; 6]>,
    last_solid: Option<[u8; 4]>,
    last_paint: Option<(usize, usize)>,
    has_filter: bool,
    non_source_over: bool,
    unbalanced: bool,
    opaque_bg_rects: smallvec::SmallVec<[(f64, f64); 4]>,
    pattern_depth: u8,
    pattern_scale: (f64, f64),
    pattern_scratch: Vec<u8>,
    emit_text_runs: bool,
    extract_glyph_outlines: bool,
    emit_parts: bool,
    emit_glyph_text: bool,
    /// The next glyph run's text from `glyph_text`, rebased to `pending_text`.
    pending_text: String,
    pending_text_ranges: Vec<(u32, u32)>,
    pub(crate) raw_images: bool,
    pub(crate) use_quad2x2: bool,
    raw_image_bytes: usize,
}

impl Default for RecordingScene {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingScene {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            op_count: 0,
            op_counts: [0; OP_KIND_COUNT],
            glyph_run_count: 0,
            glyph_count: 0,
            fonts: Vec::new(),
            images: HashMap::new(),
            image_rgba_bytes_total: 0,
            glyph_outlines: HashMap::new(),
            glyph_seen: GlyphSeen::default(),
            font_bytes: HashMap::new(),
            font_tables: FontTableCache::default(),
            glyph_scratch: Vec::new(),
            text_scratch: String::new(),
            depth: 0,
            max_depth: 0,
            dropped_paths: 0,
            viewport_w: 0,
            viewport_h: 0,
            scroll_x: 0,
            scroll_y: 0,
            render_top_y: 0,
            render_h: 0,
            last_transform: None,
            last_solid: None,
            last_paint: None,
            has_filter: false,
            non_source_over: false,
            unbalanced: false,
            opaque_bg_rects: smallvec::SmallVec::new(),
            pattern_depth: 0,
            pattern_scale: (1.0, 1.0),
            pattern_scratch: Vec::new(),
            emit_text_runs: true,
            extract_glyph_outlines: true,
            emit_parts: true,
            emit_glyph_text: false,
            pending_text: String::new(),
            pending_text_ranges: Vec::new(),
            raw_images: false,
            use_quad2x2: false,
            raw_image_bytes: 0,
        }
    }

    pub fn for_replay() -> Self {
        let mut s = Self::new();
        s.emit_text_runs = false;
        s.extract_glyph_outlines = false;
        s.emit_parts = false;
        s
    }

    /// A replay scene that also records each glyph run's source text for a PDF text layer.
    pub fn for_pdf() -> Self {
        let mut s = Self::for_replay();
        s.emit_glyph_text = true;
        s
    }

    pub fn set_viewport(&mut self, w: u32, h: u32, scroll_x: u32, scroll_y: u32) {
        self.viewport_w = w;
        self.viewport_h = h;
        self.scroll_x = scroll_x;
        self.scroll_y = scroll_y;
        if self.render_h == 0 {
            self.render_top_y = scroll_y;
            self.render_h = h;
        }
    }

    pub fn set_render_region(&mut self, render_top_y: u32, render_h: u32) {
        self.render_top_y = render_top_y;
        self.render_h = render_h;
    }

    pub fn finish_framed(self) -> Vec<u8> {
        let has_resources = !self.images.is_empty() || !self.fonts.is_empty();

        let mut resource_bytes_estimate = 0usize;
        for info in self.images.values() {
            let payload_len = match info.format {
                0 | IMAGE_FORMAT_QOI | IMAGE_FORMAT_QUAD2X2 => info.wire_bytes.data().len(),
                IMAGE_FORMAT_QOI_PENDING => {
                    info.wire_bytes.data().len() / 4 * 3 + QOI_END_MARKER_BYTES
                }
                IMAGE_FORMAT_QUAD2X2_PENDING => {
                    info.wire_bytes.data().len() / 2 + QUAD2X2_HEADER_BYTES
                }
                2 => 8,
                _ => 0,
            };
            resource_bytes_estimate += RESOURCE_ENTRY_HEADER_BYTES + payload_len;
        }
        resource_bytes_estimate +=
            (RESOURCE_ENTRY_HEADER_BYTES + FONT_METADATA_BYTES) * self.fonts.len();

        let emit_meta = self.op_count > 0;
        let meta_len = if emit_meta { 5 } else { 0 };
        let capacity = HEADER_SIZE
            + meta_len
            + self.buf.len()
            + SCENE_RESOURCE_COUNT_BYTES
            + resource_bytes_estimate;
        let mut out = Vec::with_capacity(capacity);

        let resource_offset: u32 = if has_resources {
            (HEADER_SIZE + meta_len + self.buf.len()) as u32
        } else {
            0
        };

        out.extend_from_slice(&HEADER_MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        out.extend_from_slice(&self.viewport_w.to_le_bytes());
        out.extend_from_slice(&self.viewport_h.to_le_bytes());
        out.extend_from_slice(&self.scroll_x.to_le_bytes());
        out.extend_from_slice(&self.scroll_y.to_le_bytes());
        out.extend_from_slice(&self.op_count.to_le_bytes());
        out.extend_from_slice(&resource_offset.to_le_bytes());
        out.extend_from_slice(&self.render_top_y.to_le_bytes());
        out.extend_from_slice(&self.render_h.to_le_bytes());
        debug_assert_eq!(out.len(), HEADER_SIZE);

        if emit_meta {
            let rw = self.viewport_w as f64;
            let rh = if self.render_h > 0 {
                self.render_h as f64
            } else {
                self.viewport_h as f64
            };
            let opaque_bg = self.viewport_w > 0
                && self.viewport_h > 0
                && rh > 0.0
                && self
                    .opaque_bg_rects
                    .iter()
                    .any(|&(x1, y1)| x1 >= rw && y1 >= rh);
            let mut flags = 0u32;
            if self.non_source_over {
                flags |= SCENE_FLAG_HAS_NON_SOURCE_OVER;
            }
            if self.has_filter {
                flags |= SCENE_FLAG_HAS_FILTER;
            }
            if opaque_bg {
                flags |= SCENE_FLAG_OPAQUE_BG;
            }
            if self.unbalanced || self.depth != 0 {
                flags |= SCENE_FLAG_UNBALANCED;
            }
            out.push(TAG_SCENE_META);
            out.extend_from_slice(&flags.to_le_bytes());
        }

        out.extend_from_slice(&self.buf);

        if resource_offset != 0 {
            let total_count = self.images.len() + self.fonts.len();
            out.extend_from_slice(&(total_count as u32).to_le_bytes());

            let mut hashes: Vec<u64> = self.images.keys().copied().collect();
            hashes.sort_unstable();
            for hash in hashes {
                if let Some(info) = self.images.get(&hash) {
                    write_image_entry(&mut out, hash, info);
                }
            }
            for (font_id, (_, meta)) in self.fonts.iter().enumerate() {
                let mut payload = [0u8; FONT_METADATA_BYTES];
                payload[0..8].copy_from_slice(&meta.stable_hash.to_le_bytes());
                payload[8..16].copy_from_slice(&meta.blob_hash.to_le_bytes());
                payload[16..20].copy_from_slice(&meta.face_index.to_le_bytes());
                write_resource_entry(
                    &mut out,
                    font_id as u64,
                    0,
                    meta.upem as u32,
                    RES_KIND_FONT_METADATA,
                    0,
                    &payload,
                );
            }
        }
        out
    }

    pub fn drain_image_needed(&mut self) -> Vec<(u64, u32, u32)> {
        self.images
            .iter()
            .filter(|(_, info)| info.format == 2)
            .map(|(hash, info)| (*hash, info.needed_w, info.needed_h))
            .collect()
    }

    pub(crate) fn image_hashes(&self) -> impl Iterator<Item = u64> + '_ {
        self.images.keys().copied()
    }

    pub fn drain_rbi_images(&mut self) -> Vec<(u64, ImageInfo)> {
        let mut out = Vec::new();
        for (hash, info) in self.images.iter_mut() {
            let shippable = *hash & ENGINE_KEY_MARKER != 0 || !info.wire_bytes.data().is_empty();
            if !matches!(
                info.format,
                0 | IMAGE_FORMAT_QOI
                    | IMAGE_FORMAT_QOI_PENDING
                    | IMAGE_FORMAT_QUAD2X2
                    | IMAGE_FORMAT_QUAD2X2_PENDING
            ) && shippable
            {
                let taken = ImageInfo {
                    width: info.width,
                    height: info.height,
                    wire_bytes: std::mem::replace(&mut info.wire_bytes, Blob::from(Vec::new())),
                    format: info.format,
                    needed_w: info.needed_w,
                    needed_h: info.needed_h,
                };
                out.push((*hash, taken));
            }
        }
        out
    }

    pub fn drain_glyph_outlines(&mut self) -> Vec<(u64, Vec<u8>)> {
        let mut out = Vec::with_capacity(self.glyph_outlines.len());
        let outlines = std::mem::take(&mut self.glyph_outlines);
        for ((font_id, glyph_id), path_bytes) in outlines {
            let stable = self.font_stable_hash(font_id);
            let wire_hash = mix64(stable, glyph_id);
            out.push((wire_hash, path_bytes));
        }
        out
    }

    pub fn set_glyph_seen(&mut self, seen: GlyphSeen) {
        self.glyph_seen = seen;
    }

    pub fn take_glyph_seen(&mut self) -> GlyphSeen {
        std::mem::take(&mut self.glyph_seen)
    }

    pub fn set_font_tables(&mut self, tables: FontTableCache) {
        self.font_tables = tables;
    }

    pub fn take_font_tables(&mut self) -> FontTableCache {
        std::mem::take(&mut self.font_tables)
    }

    pub fn drain_font_bytes(&mut self) -> Vec<(u64, Blob<u8>, u32)> {
        let taken = std::mem::take(&mut self.font_bytes);
        taken
            .into_iter()
            .map(|(hash, (blob, idx))| (hash, blob, idx))
            .collect()
    }

    pub fn op_stream(&self) -> &[u8] {
        &self.buf
    }

    pub fn op_count(&self) -> u32 {
        self.op_count
    }
    pub fn fill_count(&self) -> u32 {
        self.op_counts[OP_FILL]
    }
    pub fn stroke_count(&self) -> u32 {
        self.op_counts[OP_STROKE]
    }
    pub fn push_layer_count(&self) -> u32 {
        self.op_counts[OP_PUSH_LAYER]
    }
    pub fn push_clip_layer_count(&self) -> u32 {
        self.op_counts[OP_PUSH_CLIP_LAYER]
    }
    pub fn pop_layer_count(&self) -> u32 {
        self.op_counts[OP_POP_LAYER]
    }
    pub fn glyph_run_count(&self) -> u32 {
        self.glyph_run_count
    }
    pub fn glyph_count(&self) -> u64 {
        self.glyph_count
    }
    pub fn font_count(&self) -> usize {
        self.fonts.len()
    }
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    pub fn stats_json(&self) -> String {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut gz = GzEncoder::new(
            Vec::with_capacity(self.buf.len() / 2),
            Compression::default(),
        );
        let _ = gz.write_all(&self.buf);
        let gzipped = gz.finish().unwrap_or_default();

        let mut framed = Vec::with_capacity(HEADER_SIZE + self.buf.len());
        framed.extend_from_slice(&HEADER_MAGIC);
        framed.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        framed.extend_from_slice(&self.viewport_w.to_le_bytes());
        framed.extend_from_slice(&self.viewport_h.to_le_bytes());
        framed.extend_from_slice(&self.scroll_x.to_le_bytes());
        framed.extend_from_slice(&self.scroll_y.to_le_bytes());
        framed.extend_from_slice(&self.op_count.to_le_bytes());
        framed.extend_from_slice(&0u32.to_le_bytes());
        framed.extend_from_slice(&self.render_top_y.to_le_bytes());
        framed.extend_from_slice(&self.render_h.to_le_bytes());
        framed.extend_from_slice(&self.buf);
        let mut vis = crate::paint::scene_decode::StatsVisitor::default();
        let _ = crate::paint::scene_decode::decode(&framed, &mut vis);
        let bb = |tag: u8| -> (u64, u64) {
            let i = (tag as usize) & 0x0f;
            (vis.count_by_tag[i], vis.bytes_by_tag[i])
        };
        let (c_push, b_push) = bb(TAG_PUSH_LAYER);
        let (c_clip, b_clip) = bb(TAG_PUSH_CLIP_LAYER);
        let (c_pop, b_pop) = bb(TAG_POP_LAYER);
        let (c_fill, b_fill) = bb(TAG_FILL);
        let (c_stroke, b_stroke) = bb(TAG_STROKE);
        let (c_glyph, b_glyph) = bb(TAG_GLYPH_RUN);
        let (c_shadow, b_shadow) = bb(TAG_BOX_SHADOW);
        let (c_text, b_text) = bb(TAG_TEXT_RUN);

        format!(
            concat!(
                "{{",
                "\"sceneBytes\":{sb},",
                "\"sceneBytesGzipped\":{gb},",
                "\"opCount\":{oc},",
                "\"opsByKind\":{{",
                "\"pushLayer\":{k0},",
                "\"pushClipLayer\":{k1},",
                "\"popLayer\":{k2},",
                "\"fill\":{k3},",
                "\"stroke\":{k4},",
                "\"glyphRun\":{k5},",
                "\"boxShadow\":{k6}",
                "}},",
                "\"decoded\":{{",
                "\"textRunCount\":{v_tr},",
                "\"textCharTotal\":{v_tc},",
                "\"glyphRunCount\":{v_gr},",
                "\"glyphTotal\":{v_gt}",
                "}},",
                "\"bytesByKind\":{{",
                "\"pushLayer\":{{\"c\":{c_push},\"b\":{b_push}}},",
                "\"pushClipLayer\":{{\"c\":{c_clip},\"b\":{b_clip}}},",
                "\"popLayer\":{{\"c\":{c_pop},\"b\":{b_pop}}},",
                "\"fill\":{{\"c\":{c_fill},\"b\":{b_fill}}},",
                "\"stroke\":{{\"c\":{c_stroke},\"b\":{b_stroke}}},",
                "\"glyphRun\":{{\"c\":{c_glyph},\"b\":{b_glyph}}},",
                "\"boxShadow\":{{\"c\":{c_shadow},\"b\":{b_shadow}}},",
                "\"textRun\":{{\"c\":{c_text},\"b\":{b_text}}}",
                "}},",
                "\"glyphRunCount\":{grc},",
                "\"glyphCount\":{gc},",
                "\"fontCount\":{fc},",
                "\"imageCount\":{ic},",
                "\"imageRgbaBytesTotal\":{ib},",
                "\"maxLayerDepth\":{md},",
                "\"droppedPaths\":{dp}",
                "}}"
            ),
            sb = self.buf.len(),
            gb = gzipped.len(),
            oc = self.op_count,
            k0 = self.op_counts[OP_PUSH_LAYER],
            k1 = self.op_counts[OP_PUSH_CLIP_LAYER],
            k2 = self.op_counts[OP_POP_LAYER],
            k3 = self.op_counts[OP_FILL],
            k4 = self.op_counts[OP_STROKE],
            k5 = self.op_counts[OP_GLYPH_RUN],
            k6 = self.op_counts[OP_BOX_SHADOW],
            grc = self.glyph_run_count,
            gc = self.glyph_count,
            fc = self.fonts.len(),
            ic = self.images.len(),
            ib = self.image_rgba_bytes_total,
            md = self.max_depth,
            dp = self.dropped_paths,
            v_tr = vis.text_run,
            v_tc = vis.text_char_total,
            v_gr = vis.glyph_run,
            v_gt = vis.glyph_total,
            c_push = c_push,
            b_push = b_push,
            c_clip = c_clip,
            b_clip = b_clip,
            c_pop = c_pop,
            b_pop = b_pop,
            c_fill = c_fill,
            b_fill = b_fill,
            c_stroke = c_stroke,
            b_stroke = b_stroke,
            c_glyph = c_glyph,
            b_glyph = b_glyph,
            c_shadow = c_shadow,
            b_shadow = b_shadow,
            c_text = c_text,
            b_text = b_text,
        )
    }

    #[inline]
    // Part markers are wire metadata, not entries in the KSC0 operation count.
    fn tag_untracked(&mut self, tag: u8) {
        self.buf.push(tag);
    }

    #[inline]
    fn tag(&mut self, tag: u8, kind: usize) {
        self.buf.push(tag);
        self.op_count += 1;
        self.op_counts[kind] += 1;
    }

    #[inline]
    fn w_u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    #[inline]
    fn w_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn w_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn w_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn w_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn w_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn w_rgba8(&mut self, c: Rgba8) {
        self.buf.extend_from_slice(&[c.r, c.g, c.b, c.a]);
    }

    fn w_layer_filter(&mut self, tag: u8, filter: &anyrender::Filter) {
        use anyrender::filters::{EdgeMode, FilterEffect};
        let encode_edge = |mode: EdgeMode| -> u8 {
            match mode {
                EdgeMode::Duplicate => 0,
                EdgeMode::Wrap => 1,
                EdgeMode::Mirror => 2,
                EdgeMode::None => 3,
            }
        };
        let mut supported = Vec::new();
        for node in filter.nodes() {
            match &node.effect {
                FilterEffect::GaussianBlur(_)
                | FilterEffect::ColorMatrix(_)
                | FilterEffect::DropShadow(_) => supported.push(&node.effect),
                // Do not silently drop primitives from a multi-node filter graph
                // (e.g. an SVG `<filter>` with feFlood/feOffset/feDisplacementMap)
                // and run only the remaining subset.
                _ => return,
            }
        }
        let Ok(count) = u8::try_from(supported.len()) else {
            return;
        };
        if count == 0 {
            return;
        }
        self.has_filter = true;
        self.tag_untracked(tag);
        self.w_u8(count);
        for effect in supported {
            match effect {
                FilterEffect::GaussianBlur(blur) => {
                    self.w_u8(FILTER_GAUSSIAN_BLUR);
                    self.w_f32(blur.std_deviation_x);
                    self.w_u8(encode_edge(blur.edge_mode));
                }
                FilterEffect::ColorMatrix(matrix) => {
                    self.w_u8(FILTER_COLOR_MATRIX);
                    for v in matrix.0 {
                        self.w_f32(v);
                    }
                }
                FilterEffect::DropShadow(shadow) => {
                    self.w_u8(FILTER_DROP_SHADOW);
                    self.w_f32(shadow.dx);
                    self.w_f32(shadow.dy);
                    self.w_f32(shadow.std_deviation_x);
                    let [r, g, b, a] = shadow.color.components;
                    self.w_f32(r);
                    self.w_f32(g);
                    self.w_f32(b);
                    self.w_f32(a);
                    self.w_u8(encode_edge(shadow.edge_mode));
                }
                _ => {}
            }
        }
    }

    fn w_transform(&mut self, a: Affine) {
        let c = a.as_coeffs();
        let f: [f32; 6] = [
            c[0] as f32,
            c[1] as f32,
            c[2] as f32,
            c[3] as f32,
            c[4] as f32,
            c[5] as f32,
        ];
        const IDENT: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        if f == IDENT {
            self.w_u8(TXFORM_IDENTITY);
            self.last_transform = Some(IDENT);
            return;
        }
        if let Some(prev) = self.last_transform {
            if prev == f {
                self.w_u8(TXFORM_SAME_AS_PREV);
                return;
            }
        }
        if f[0] == 1.0 && f[1] == 0.0 && f[2] == 0.0 && f[3] == 1.0 {
            let tx = f[4];
            let ty = f[5];
            let qx = tx * Q3_UNITS_PER_PIXEL;
            let qy = ty * Q3_UNITS_PER_PIXEL;
            if fits_q3(tx)
                && fits_q3(ty)
                && (qx as i16) as f32 * Q3_PIXELS_PER_UNIT == tx
                && (qy as i16) as f32 * Q3_PIXELS_PER_UNIT == ty
            {
                self.w_u8(TXFORM_TRANSLATE_Q3);
                self.w_i16(qx as i16);
                self.w_i16(qy as i16);
            } else {
                self.w_u8(TXFORM_TRANSLATE_F32);
                self.w_f32(tx);
                self.w_f32(ty);
            }
            self.last_transform = Some(f);
            return;
        }
        self.w_u8(TXFORM_FULL);
        for v in &f {
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        self.last_transform = Some(f);
    }

    fn w_brush_transform(&mut self, bt: Option<Affine>) {
        match bt {
            None => self.w_u8(0),
            Some(a) => {
                self.w_u8(1);
                let c = a.as_coeffs();
                for v in &[
                    c[0] as f32,
                    c[1] as f32,
                    c[2] as f32,
                    c[3] as f32,
                    c[4] as f32,
                    c[5] as f32,
                ] {
                    self.buf.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Used by kitesurf-core's ordered KSC0 TextRun writer."
    )]
    fn try_emit_text_run(
        &mut self,
        font: &peniko::FontData,
        font_id: u32,
        font_size: f32,
        normalized_coords: &[NormalizedCoord],
        transform: Affine,
        rgba: Rgba8,
        glyphs: &[AnyGlyph],
        synthetic_italic: bool,
    ) -> bool {
        if glyphs.is_empty() {
            return false;
        }
        let Some(&(
            _,
            FontMeta {
                upem, stable_hash, ..
            },
        )) = self.fonts.get(font_id as usize)
        else {
            return false;
        };
        cap_fonts(&mut self.font_tables.fonts, stable_hash);
        let tables = self
            .font_tables
            .fonts
            .entry(stable_hash)
            .or_insert_with(|| {
                let rev = build_reverse_cmap(font.data.data(), font.index)?;
                let hmtx = build_hmtx_advances(font.data.data(), font.index)?;
                Some(FontTables { rev, hmtx })
            });
        let Some(FontTables { rev, hmtx }) = tables else {
            return false;
        };
        let upem = upem as f32;
        let scale = font_size / upem;

        let baseline_y = glyphs[0].y;
        self.text_scratch.clear();
        let mut kerns: Vec<(u16, i8)> = Vec::new();
        const KERN_MAX_ABS: f32 = 15.875;
        const KERN_EPSILON: f32 = 0.05;
        for (i, g) in glyphs.iter().enumerate() {
            if (g.y - baseline_y).abs() > 0.01 {
                return false;
            }
            let idx = g.id as usize;
            let cp = match rev.get(idx).and_then(|c| *c) {
                Some(cp) => cp,
                None => return false,
            };
            match char::from_u32(cp) {
                Some(c) if !c.is_control() => self.text_scratch.push(c),
                _ => return false,
            }

            if i + 1 < glyphs.len() {
                let actual = glyphs[i + 1].x - g.x;
                let hmtx_adv = hmtx.get(idx).copied().unwrap_or(0) as f32 * scale;
                let delta = actual - hmtx_adv;
                if delta.abs() > KERN_EPSILON {
                    if delta.abs() > KERN_MAX_ABS {
                        return false;
                    }
                    let dx_q3 = (delta * Q3_UNITS_PER_PIXEL).round() as i32;
                    if !(-127..=127).contains(&dx_q3) {
                        return false;
                    }
                    if i > u16::MAX as usize {
                        return false;
                    }
                    kerns.push((i as u16, dx_q3 as i8));
                }
            }
        }

        if self.text_scratch.len() > u16::MAX as usize {
            return false;
        }

        let start_x_q3 = (glyphs[0].x * Q3_UNITS_PER_PIXEL).round();
        let start_y_q3 = (baseline_y * Q3_UNITS_PER_PIXEL).round();
        if !(-32_768.0..=32_767.0).contains(&start_x_q3)
            || !(-32_768.0..=32_767.0).contains(&start_y_q3)
        {
            return false;
        }
        let start_x_i16 = start_x_q3 as i16;
        let start_y_i16 = start_y_q3 as i16;

        self.tag(TAG_TEXT_RUN, OP_GLYPH_RUN);
        self.w_u32(font_id);
        self.w_f32(font_size);
        let coord_len = normalized_coords.len().min(u16::MAX as usize) as u16;
        self.w_u16(coord_len);
        for c in &normalized_coords[..coord_len as usize] {
            self.w_i16(*c);
        }
        self.w_transform(transform);
        self.w_solid_paint(rgba);
        self.buf.extend_from_slice(&start_x_i16.to_le_bytes());
        self.buf.extend_from_slice(&start_y_i16.to_le_bytes());
        self.w_u16(self.text_scratch.len() as u16);
        let text = std::mem::take(&mut self.text_scratch);
        self.buf.extend_from_slice(text.as_bytes());
        self.text_scratch = text;
        self.w_u16(kerns.len() as u16);
        for (char_idx, dx) in &kerns {
            self.w_u16(*char_idx);
            self.buf.push(*dx as u8);
        }
        self.w_u8(u8::from(synthetic_italic));
        true
    }

    fn w_rect_coords(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if fits_q3(x0) && fits_q3(y0) && fits_q3(x1) && fits_q3(y1) {
            self.w_u8(PATH_PREC_RECT_Q3);
            self.w_q3(x0);
            self.w_q3(y0);
            self.w_q3(x1);
            self.w_q3(y1);
        } else {
            self.w_u8(PATH_PREC_RECT_F32);
            self.w_f32(x0);
            self.w_f32(y0);
            self.w_f32(x1);
            self.w_f32(y1);
        }
    }

    fn w_path(&mut self, shape: &impl Shape, transform: Affine) -> bool {
        self.w_path_opt_rect(shape, false, transform).0
    }

    fn w_path_opt_rect(
        &mut self,
        shape: &impl Shape,
        fold_bez_rect: bool,
        transform: Affine,
    ) -> (bool, Option<[f32; 4]>) {
        if let Some(rect) = shape.as_rect() {
            let coords = [
                rect.x0 as f32,
                rect.y0 as f32,
                rect.x1 as f32,
                rect.y1 as f32,
            ];
            self.w_rect_coords(coords[0], coords[1], coords[2], coords[3]);
            return (true, Some(coords));
        }
        let mut els: smallvec::SmallVec<[(u8, [f32; 6]); 32]> = smallvec::SmallVec::new();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let track =
            |x: f32, y: f32, min_x: &mut f32, min_y: &mut f32, max_x: &mut f32, max_y: &mut f32| {
                if x < *min_x {
                    *min_x = x;
                }
                if x > *max_x {
                    *max_x = x;
                }
                if y < *min_y {
                    *min_y = y;
                }
                if y > *max_y {
                    *max_y = y;
                }
            };
        for el in shape.path_elements(0.25) {
            match el {
                PathEl::MoveTo(p) => {
                    let x = p.x as f32;
                    let y = p.y as f32;
                    track(x, y, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    els.push((PATH_MOVE, [x, y, 0., 0., 0., 0.]));
                }
                PathEl::LineTo(p) => {
                    let x = p.x as f32;
                    let y = p.y as f32;
                    track(x, y, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    els.push((PATH_LINE, [x, y, 0., 0., 0., 0.]));
                }
                PathEl::QuadTo(c, p) => {
                    let cx = c.x as f32;
                    let cy = c.y as f32;
                    let x = p.x as f32;
                    let y = p.y as f32;
                    track(cx, cy, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    track(x, y, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    els.push((PATH_QUAD, [cx, cy, x, y, 0., 0.]));
                }
                PathEl::CurveTo(c1, c2, p) => {
                    let c1x = c1.x as f32;
                    let c1y = c1.y as f32;
                    let c2x = c2.x as f32;
                    let c2y = c2.y as f32;
                    let x = p.x as f32;
                    let y = p.y as f32;
                    track(c1x, c1y, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    track(c2x, c2y, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    track(x, y, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    els.push((PATH_CURVE, [c1x, c1y, c2x, c2y, x, y]));
                }
                PathEl::ClosePath => {
                    els.push((PATH_CLOSE, [0.; 6]));
                }
            }
        }
        if els.is_empty() {
            self.w_u8(PATH_PREC_Q3);
            self.w_u8(PATH_END);
            return (false, None);
        }
        if fold_bez_rect {
            if let Some((rx0, ry0, rx1, ry1)) = els_as_axis_aligned_rect(&els).filter(|rect| {
                rect_fold_matches_transform(transform, rect.0, rect.1, rect.2, rect.3)
            }) {
                self.w_rect_coords(rx0, ry0, rx1, ry1);
                return (true, Some([rx0, ry0, rx1, ry1]));
            }
        }
        if fits_q3(min_x) && fits_q3(max_x) && fits_q3(min_y) && fits_q3(max_y) {
            self.w_u8(PATH_PREC_Q3);
            for (tag, c) in &els {
                self.w_u8(*tag);
                match *tag {
                    PATH_MOVE | PATH_LINE => {
                        self.w_q3(c[0]);
                        self.w_q3(c[1]);
                    }
                    PATH_QUAD => {
                        self.w_q3(c[0]);
                        self.w_q3(c[1]);
                        self.w_q3(c[2]);
                        self.w_q3(c[3]);
                    }
                    PATH_CURVE => {
                        self.w_q3(c[0]);
                        self.w_q3(c[1]);
                        self.w_q3(c[2]);
                        self.w_q3(c[3]);
                        self.w_q3(c[4]);
                        self.w_q3(c[5]);
                    }
                    PATH_CLOSE => {}
                    _ => unreachable!(),
                }
            }
        } else {
            self.w_u8(PATH_PREC_F32);
            for (tag, c) in &els {
                self.w_u8(*tag);
                match *tag {
                    PATH_MOVE | PATH_LINE => {
                        self.w_f32(c[0]);
                        self.w_f32(c[1]);
                    }
                    PATH_QUAD => {
                        self.w_f32(c[0]);
                        self.w_f32(c[1]);
                        self.w_f32(c[2]);
                        self.w_f32(c[3]);
                    }
                    PATH_CURVE => {
                        self.w_f32(c[0]);
                        self.w_f32(c[1]);
                        self.w_f32(c[2]);
                        self.w_f32(c[3]);
                        self.w_f32(c[4]);
                        self.w_f32(c[5]);
                    }
                    PATH_CLOSE => {}
                    _ => unreachable!(),
                }
            }
        }
        self.w_u8(PATH_END);
        (true, None)
    }

    #[inline]
    fn w_q3(&mut self, v: f32) {
        let q = (v * Q3_UNITS_PER_PIXEL)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        self.buf.extend_from_slice(&q.to_le_bytes());
    }

    /// Writes `tag` and its payload, collapsing an identical repeat to `PAINT_SAME_AS_PREV`.
    fn w_paint_op(&mut self, tag: u8, write: impl FnOnce(&mut Self)) {
        let start = self.buf.len();
        self.w_u8(tag);
        write(self);
        let end = self.buf.len();
        if let Some((prev_start, prev_end)) = self.last_paint {
            if self.buf[prev_start..prev_end] == self.buf[start..end] {
                self.buf.truncate(start);
                self.w_u8(PAINT_SAME_AS_PREV);
                return;
            }
        }
        self.last_solid = None;
        self.last_paint = Some((start, end));
    }

    #[inline]
    fn w_solid_paint(&mut self, c: Rgba8) {
        let rgba = [c.r, c.g, c.b, c.a];
        if self.last_solid == Some(rgba) {
            self.w_u8(PAINT_SAME_AS_PREV);
            return;
        }
        self.w_u8(PAINT_SOLID);
        self.buf.extend_from_slice(&rgba);
        self.last_solid = Some(rgba);
        self.last_paint = None;
    }

    fn w_paint(&mut self, p: &PaintRef<'_>, scale: (f64, f64), pattern_scale: (f64, f64)) {
        match p {
            Paint::Solid(c) => self.w_solid_paint(c.to_rgba8()),
            Paint::Gradient(g) => self.w_paint_op(PAINT_GRADIENT, |s| s.w_gradient(g)),
            Paint::Image(img_ref) => {
                let hash = self.record_image(img_ref, scale);
                self.w_paint_op(PAINT_IMAGE, |s| s.w_u64(hash));
            }
            Paint::Pattern(pattern) => {
                self.w_paint_op(PAINT_PATTERN, |s| s.w_pattern(pattern, pattern_scale))
            }
            _ => self.w_solid_paint(peniko::Color::TRANSPARENT.to_rgba8()),
        }
    }

    fn w_pattern(&mut self, pattern: &anyrender::Pattern, outer_scale: (f64, f64)) {
        let tile = pattern.tile();
        let saved_buf = std::mem::replace(&mut self.buf, std::mem::take(&mut self.pattern_scratch));
        self.buf.clear();
        let saved_op_count = self.op_count;
        let saved_op_counts = self.op_counts;
        let saved_glyph_run_count = self.glyph_run_count;
        let saved_glyph_count = self.glyph_count;
        let saved_dropped_paths = self.dropped_paths;
        let saved_depth = self.depth;
        let saved_max_depth = self.max_depth;
        let saved_last_transform = self.last_transform.take();
        let saved_last_solid = self.last_solid.take();
        let saved_last_paint = self.last_paint.take();
        let saved_has_filter = self.has_filter;
        let saved_non_source_over = self.non_source_over;
        let saved_unbalanced = self.unbalanced;
        let saved_opaque_bg = std::mem::take(&mut self.opaque_bg_rects);
        let saved_emit_parts = self.emit_parts;
        let saved_emit_text_runs = self.emit_text_runs;
        let saved_emit_glyph_text = self.emit_glyph_text;
        let saved_pending_text = std::mem::take(&mut self.pending_text);
        let saved_pending_text_ranges = std::mem::take(&mut self.pending_text_ranges);

        self.op_count = 0;
        self.glyph_run_count = 0;
        self.glyph_count = 0;
        self.dropped_paths = 0;
        self.depth = 0;
        self.has_filter = false;
        self.non_source_over = false;
        self.unbalanced = false;
        self.emit_parts = false;
        self.emit_text_runs = false;
        self.emit_glyph_text = false;
        self.pattern_depth += 1;
        let saved_pattern_scale = self.pattern_scale;
        self.pattern_scale = (
            saved_pattern_scale.0 * outer_scale.0,
            saved_pattern_scale.1 * outer_scale.1,
        );

        pattern.scene().replay(self, Affine::IDENTITY);

        self.pattern_scale = saved_pattern_scale;
        self.pattern_depth -= 1;
        let sub_buf = std::mem::replace(&mut self.buf, saved_buf);
        self.op_count = saved_op_count;
        self.op_counts = saved_op_counts;
        self.glyph_run_count = saved_glyph_run_count;
        self.glyph_count = saved_glyph_count;
        self.dropped_paths = saved_dropped_paths;
        self.depth = saved_depth;
        self.max_depth = saved_max_depth;
        self.last_transform = saved_last_transform;
        self.last_solid = saved_last_solid;
        self.last_paint = saved_last_paint;
        self.has_filter = saved_has_filter;
        self.non_source_over = saved_non_source_over;
        self.unbalanced = saved_unbalanced;
        self.opaque_bg_rects = saved_opaque_bg;
        self.emit_parts = saved_emit_parts;
        self.emit_text_runs = saved_emit_text_runs;
        self.emit_glyph_text = saved_emit_glyph_text;
        self.pending_text = saved_pending_text;
        self.pending_text_ranges = saved_pending_text_ranges;

        self.w_f32(tile.x0 as f32);
        self.w_f32(tile.y0 as f32);
        self.w_f32(tile.x1 as f32);
        self.w_f32(tile.y1 as f32);
        self.w_u32(sub_buf.len() as u32);
        self.buf.extend_from_slice(&sub_buf);
        self.pattern_scratch = sub_buf;
        self.pattern_scratch.clear();
    }

    fn w_gradient(&mut self, g: &peniko::Gradient) {
        use peniko::GradientKind;
        let (kind_tag, geom_floats): (u8, [f32; 6]) = match &g.kind {
            GradientKind::Linear(pos) => (
                0,
                [
                    pos.start.x as f32,
                    pos.start.y as f32,
                    pos.end.x as f32,
                    pos.end.y as f32,
                    0.0,
                    0.0,
                ],
            ),
            GradientKind::Radial(pos) => (
                1,
                [
                    pos.start_center.x as f32,
                    pos.start_center.y as f32,
                    pos.start_radius,
                    pos.end_center.x as f32,
                    pos.end_center.y as f32,
                    pos.end_radius,
                ],
            ),
            GradientKind::Sweep(pos) => (
                2,
                [
                    pos.center.x as f32,
                    pos.center.y as f32,
                    pos.start_angle,
                    pos.end_angle,
                    0.0,
                    0.0,
                ],
            ),
        };
        let geom_len: usize = match kind_tag {
            0 => 4,
            1 => 6,
            _ => 4,
        };
        self.w_u8(kind_tag);
        self.w_u8(g.extend as u8);
        self.w_u8(g.interpolation_cs as u8);
        self.w_u8(g.hue_direction as u8);
        self.w_u8(g.interpolation_alpha_space as u8);
        for v in &geom_floats[..geom_len] {
            self.w_f32(*v);
        }
        let stop_count = u16::try_from(g.stops.0.len()).unwrap_or(u16::MAX);
        self.w_u16(stop_count);
        for stop in g.stops.0.iter().take(usize::from(stop_count)) {
            self.w_f32(stop.offset);
            self.w_u8(stop.color.cs as u8);
            for c in &stop.color.components {
                self.w_f32(*c);
            }
        }
    }

    fn record_image(&mut self, brush: &peniko::ImageBrushRef<'_>, scale: (f64, f64)) -> u64 {
        use peniko::ImageFormat;
        let img = brush.image;
        if img.width == 0 || img.height == 0 {
            return 0;
        }
        let needed_w =
            ((img.width as f64 * scale.0 * self.pattern_scale.0).ceil() as u32).clamp(1, img.width);
        let needed_h = ((img.height as f64 * scale.1 * self.pattern_scale.1).ceil() as u32)
            .clamp(1, img.height);
        match img.format {
            ImageFormat::Rgba8 => {}
            _ => return 0,
        };
        let rgba = img.data.data();
        let rgba_len = (img.width as usize)
            .checked_mul(img.height as usize)
            .and_then(|px| px.checked_mul(4));
        let encoded_payload = rgba_len != Some(rgba.len());
        let engine_key = if encoded_payload && img.data.id() & ENGINE_KEY_MARKER != 0 {
            Some(img.data.id())
        } else {
            None
        };
        let hash = match engine_key {
            Some(key) => key,
            None => {
                let content_hash = if encoded_payload {
                    blob_content_hash(rgba)
                } else if let Some(hash) = presented_hash(rgba.as_ptr() as usize, rgba.len()) {
                    hash
                } else {
                    image_hash_u64(rgba)
                };
                mix64(content_hash ^ ((img.width as u64) << 32), img.height)
            }
        };
        if encoded_payload {
            if let Some(info) = self.images.get_mut(&hash) {
                info.needed_w = info.needed_w.max(needed_w);
                info.needed_h = info.needed_h.max(needed_h);
            } else {
                self.image_rgba_bytes_total += rgba.len();
                self.images.insert(
                    hash,
                    ImageInfo {
                        width: img.width,
                        height: img.height,
                        wire_bytes: img.data.clone(),
                        format: 2,
                        needed_w,
                        needed_h,
                    },
                );
            }
            return hash;
        }
        if !self.images.contains_key(&hash) {
            self.image_rgba_bytes_total += rgba.len();
            let raw = self.raw_images
                && rgba.len() <= MAX_RAW_IMAGE_BYTES.saturating_sub(self.raw_image_bytes);
            let (wire_bytes, format_u8) = if raw && rgba.len() >= MIN_QOI_IMAGE_BYTES {
                let pending = if self.use_quad2x2 && img.width >= 2 && img.height >= 2 {
                    IMAGE_FORMAT_QUAD2X2_PENDING
                } else {
                    IMAGE_FORMAT_QOI_PENDING
                };
                (img.data.clone(), pending)
            } else if raw {
                (img.data.clone(), 0u8)
            } else if rgba.len() >= MIN_WEBP_IMAGE_BYTES {
                match encode_webp_lossless(rgba, img.width, img.height) {
                    Some(webp) => (Blob::from(webp), 1u8),
                    None => (img.data.clone(), 0u8),
                }
            } else {
                (img.data.clone(), 0u8)
            };
            // Compressed inline formats shrink the wire, but the budget counts decoded pixels.
            if matches!(
                format_u8,
                0 | IMAGE_FORMAT_QOI
                    | IMAGE_FORMAT_QOI_PENDING
                    | IMAGE_FORMAT_QUAD2X2
                    | IMAGE_FORMAT_QUAD2X2_PENDING
            ) {
                self.raw_image_bytes += rgba.len();
            }
            self.images.insert(
                hash,
                ImageInfo {
                    width: img.width,
                    height: img.height,
                    wire_bytes,
                    format: format_u8,
                    needed_w: img.width,
                    needed_h: img.height,
                },
            );
        }
        hash
    }

    fn font_stable_hash(&self, font_id: u32) -> u64 {
        self.fonts
            .get(font_id as usize)
            .map_or(0, |(_, m)| m.stable_hash)
    }

    fn record_font(&mut self, font: &peniko::FontData, coords: &[NormalizedCoord]) -> u32 {
        let ptr = font.data.data().as_ptr() as usize;
        let key = FontKey::new(ptr, font.index, coords);
        if let Some(id) = self.fonts.iter().position(|(k, _)| *k == key) {
            return id as u32;
        }
        let blob_hash = blob_content_hash(font.data.data());
        let mut coord_bytes = Vec::with_capacity(coords.len() * 2);
        for c in coords {
            coord_bytes.extend_from_slice(&c.to_le_bytes());
        }
        let stable_hash = mix_coord_hash(blob_hash, &coord_bytes);
        let upem = extract_font_upem(font).unwrap_or(1000);
        let id = self.fonts.len() as u32;
        self.fonts.push((
            key,
            FontMeta {
                upem,
                stable_hash,
                blob_hash,
                face_index: font.index,
            },
        ));
        self.font_bytes
            .entry(font_data_key(blob_hash, font.index))
            .or_insert_with(|| (font.data.clone(), font.index));
        id
    }

    fn record_glyph_outline(
        &mut self,
        font: &peniko::FontData,
        coords: &[NormalizedCoord],
        font_id: u32,
        glyph_id: u32,
    ) {
        let key = (font_id, glyph_id);
        if self.glyph_outlines.contains_key(&key) {
            return;
        }
        let path_bytes = extract_glyph_outline(font, coords, glyph_id).unwrap_or_default();
        self.glyph_outlines.insert(key, path_bytes);
    }
}

struct FontTables {
    rev: Vec<Option<u32>>,
    hmtx: Vec<u16>,
}

#[derive(Default)]
pub struct FontTableCache {
    fonts: HashMap<u64, Option<FontTables>>,
}

const MAX_CACHED_FONTS: usize = 32;

fn cap_fonts<V>(map: &mut HashMap<u64, V>, key: u64) {
    if map.len() >= MAX_CACHED_FONTS && !map.contains_key(&key) {
        map.clear();
    }
}

#[derive(Default)]
pub struct GlyphSeen {
    fonts: HashMap<u64, Vec<u64>>,
}

impl GlyphSeen {
    fn bits_for(&mut self, font: u64) -> &mut Vec<u64> {
        cap_fonts(&mut self.fonts, font);
        self.fonts.entry(font).or_default()
    }

    fn mark(bits: &mut Vec<u64>, glyph: u32) {
        let (word, mask) = (glyph as usize / 64, 1u64 << (glyph % 64));
        if word >= bits.len() {
            bits.resize(word + 1, 0);
        }
        bits[word] |= mask;
    }

    fn is_marked(bits: &[u64], glyph: u32) -> bool {
        let (word, mask) = (glyph as usize / 64, 1u64 << (glyph % 64));
        bits.get(word).is_some_and(|w| w & mask != 0)
    }
}

#[cfg(test)]
thread_local! {
    static TEST_PAINT_PANIC: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn arm_test_paint_panic(at: &'static str) {
    TEST_PAINT_PANIC.with(|c| c.set(Some(at)));
}

#[cfg(test)]
fn trip_test_paint_panic(at: &'static str) {
    TEST_PAINT_PANIC.with(|c| {
        if c.get() == Some(at) {
            c.set(None);
            panic!("injected paint panic at {at}");
        }
    });
}

pub(crate) fn is_pure_skew(t: Affine) -> bool {
    let c = t.as_coeffs();
    const EPS: f64 = 1e-6;
    (c[0] - 1.0).abs() < EPS
        && c[1].abs() < EPS
        && (c[3] - 1.0).abs() < EPS
        && c[4].abs() < EPS
        && c[5].abs() < EPS
        && c[2].abs() > EPS
}

impl RenderContext for RecordingScene {}

fn part_code(p: anyrender::ScenePart) -> u8 {
    use anyrender::ScenePart as P;
    match p {
        P::Background => 0,
        P::Border => 1,
        P::Outline => 2,
        P::TableBorder => 3,
        P::TableRowBackground => 4,
        P::TextDecoration => 5,
        P::Marker => 6,
        P::Checkbox { checked: false } => 7,
        P::Checkbox { checked: true } => 8,
        P::Radio { checked: false } => 9,
        P::Radio { checked: true } => 10,
    }
}

impl anyrender::PaintScene for RecordingScene {
    fn begin_part(&mut self, node_id: u64, part: anyrender::ScenePart) {
        if !self.emit_parts {
            return;
        }
        self.tag_untracked(TAG_PART);
        self.w_u8(1);
        self.w_u64(node_id);
        self.w_u8(part_code(part));
    }

    fn end_part(&mut self) {
        if !self.emit_parts {
            return;
        }
        self.tag_untracked(TAG_PART);
        self.w_u8(0);
    }

    fn wants_glyph_text(&self) -> bool {
        self.emit_glyph_text
    }

    fn glyph_text(&mut self, text: &str, glyph_ranges: &[std::ops::Range<usize>]) {
        self.pending_text.clear();
        self.pending_text_ranges.clear();
        if !self.emit_glyph_text {
            return;
        }
        let lo = glyph_ranges.iter().map(|r| r.start).min().unwrap_or(0);
        let hi = glyph_ranges.iter().map(|r| r.end).max().unwrap_or(0);
        let Some(slice) = text.get(lo..hi) else {
            return;
        };
        if u32::try_from(slice.len()).is_err() {
            return;
        }
        self.pending_text.push_str(slice);
        self.pending_text_ranges.extend(
            glyph_ranges
                .iter()
                .map(|r| ((r.start - lo) as u32, (r.end - lo) as u32)),
        );
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.op_count = 0;
        self.op_counts = [0; OP_KIND_COUNT];
        self.glyph_run_count = 0;
        self.glyph_count = 0;
        self.depth = 0;
        self.max_depth = 0;
        self.dropped_paths = 0;
        self.last_transform = None;
        self.last_solid = None;
        self.last_paint = None;
        self.has_filter = false;
        self.non_source_over = false;
        self.unbalanced = false;
        self.opaque_bg_rects.clear();
        self.pattern_depth = 0;
        self.pattern_scale = (1.0, 1.0);
        self.pending_text.clear();
        self.pending_text_ranges.clear();
    }

    // The wire carries no clip fill rule, so clips replay non-zero.
    // blitz-paint only clips non-zero; an SVG `clip-rule: evenodd`
    // clip-path (anyrender_svg) loses its rule, as it did before
    // anyrender 0.14 added the parameter.
    fn push_layer(
        &mut self,
        _fill: PenikoFill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<Arc<anyrender::Filter>>,
        backdrop_filter: Option<Arc<anyrender::Filter>>,
    ) {
        if let Some(ref f) = filter {
            self.w_layer_filter(TAG_LAYER_FILTER, f);
        }
        if let Some(ref bf) = backdrop_filter {
            self.w_layer_filter(TAG_BACKDROP_FILTER, bf);
        }
        self.tag(TAG_PUSH_LAYER, OP_PUSH_LAYER);
        let bm: BlendMode = blend.into();
        if bm.compose != peniko::Compose::SrcOver {
            self.non_source_over = true;
        }
        let mix_byte = bm.mix as u8 as u16;
        let compose_byte = bm.compose as u8 as u16;
        self.w_u16(mix_byte | (compose_byte << 8));
        self.w_f32(alpha);
        self.w_transform(transform);
        if !self.w_path(clip, transform) {
            self.dropped_paths += 1;
        }
        self.depth += 1;
        if self.depth > self.max_depth {
            self.max_depth = self.depth;
        }
    }

    fn push_clip_layer(&mut self, _fill: PenikoFill, transform: Affine, clip: &impl Shape) {
        if clip.as_rect().is_some() {
            self.tag_untracked(TAG_RECT_CLIP);
        }
        self.tag(TAG_PUSH_CLIP_LAYER, OP_PUSH_CLIP_LAYER);
        self.w_transform(transform);
        if !self.w_path_opt_rect(clip, true, transform).0 {
            self.dropped_paths += 1;
        }
        self.depth += 1;
        if self.depth > self.max_depth {
            self.max_depth = self.depth;
        }
    }

    // Counted with the compositing layers: a mask layer is one in every backend.
    fn push_mask_layer(
        &mut self,
        _fill: PenikoFill,
        mode: MaskMode,
        transform: Affine,
        clip: &impl Shape,
    ) {
        if clip.as_rect().is_some() {
            self.tag_untracked(TAG_RECT_CLIP);
        }
        self.non_source_over = true;
        self.tag(TAG_PUSH_MASK_LAYER, OP_PUSH_LAYER);
        self.w_u8(match mode {
            MaskMode::Alpha => 0,
            MaskMode::Luminance => 1,
        });
        self.w_transform(transform);
        if !self.w_path(clip, transform) {
            self.dropped_paths += 1;
        }
        self.depth += 1;
        if self.depth > self.max_depth {
            self.max_depth = self.depth;
        }
    }

    fn pop_layer(&mut self) {
        self.tag(TAG_POP_LAYER, OP_POP_LAYER);
        if self.depth == 0 {
            self.unbalanced = true;
        }
        self.depth = self.depth.saturating_sub(1);
    }

    fn stroke<'p>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'p>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
        anti_aliasing: AntiAliasing,
    ) {
        let paint_ref: PaintRef<'p> = brush.into();
        if matches!(paint_ref, Paint::Pattern(_)) && self.pattern_depth >= MAX_PATTERN_DEPTH {
            return;
        }
        if !anti_aliasing.is_enabled() {
            self.tag_untracked(TAG_ALIASED);
        }
        self.tag(TAG_STROKE, OP_STROKE);
        self.w_f32(style.width as f32);
        self.w_f32(style.miter_limit as f32);
        self.w_u8(match style.start_cap {
            kurbo::Cap::Butt => 0,
            kurbo::Cap::Round => 1,
            kurbo::Cap::Square => 2,
        });
        self.w_u8(match style.join {
            kurbo::Join::Miter => 0,
            kurbo::Join::Round => 1,
            kurbo::Join::Bevel => 2,
        });
        let dashes: Vec<f32> = style
            .dash_pattern
            .iter()
            .take(255)
            .map(|d| *d as f32)
            .collect();
        self.w_f32(style.dash_offset as f32);
        self.w_u8(dashes.len() as u8);
        for d in &dashes {
            self.w_f32(*d);
        }
        self.w_transform(transform);
        self.w_brush_transform(brush_transform);
        self.w_paint(
            &paint_ref,
            affine_scale(transform),
            affine_scale(transform * brush_transform.unwrap_or(Affine::IDENTITY)),
        );
        if !self.w_path(shape, transform) {
            self.dropped_paths += 1;
        }
    }

    fn fill<'p>(
        &mut self,
        style: PenikoFill,
        transform: Affine,
        brush: impl Into<PaintRef<'p>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
        anti_aliasing: AntiAliasing,
    ) {
        let paint_ref: PaintRef<'p> = brush.into();
        if matches!(paint_ref, Paint::Pattern(_)) && self.pattern_depth >= MAX_PATTERN_DEPTH {
            return;
        }
        if !anti_aliasing.is_enabled() {
            self.tag_untracked(TAG_ALIASED);
        }
        self.tag(TAG_FILL, OP_FILL);
        self.w_u8(match style {
            PenikoFill::NonZero => 0,
            PenikoFill::EvenOdd => 1,
        });
        self.w_transform(transform);
        self.w_brush_transform(brush_transform);
        self.w_paint(
            &paint_ref,
            affine_scale(transform),
            affine_scale(transform * brush_transform.unwrap_or(Affine::IDENTITY)),
        );
        let (has_path, maybe_rect) = self.w_path_opt_rect(shape, true, transform);
        if !has_path {
            self.dropped_paths += 1;
        }
        if self.depth == 0 {
            if let (Paint::Solid(c), Some([x0, y0, x1, y1])) = (&paint_ref, maybe_rect) {
                if c.to_rgba8().a == 255 && transform == Affine::IDENTITY {
                    let (rx0, rx1) = (x0.min(x1) as f64, x0.max(x1) as f64);
                    let (ry0, ry1) = (y0.min(y1) as f64, y0.max(y1) as f64);
                    const EPS: f64 = 1e-3;
                    let on_edge = |v: f64| (v - v.round()).abs() <= EPS;
                    if rx0 <= 0.0
                        && ry0 <= 0.0
                        && on_edge(rx0)
                        && on_edge(ry0)
                        && on_edge(rx1)
                        && on_edge(ry1)
                    {
                        self.opaque_bg_rects.push((rx1, ry1));
                    }
                }
            }
        }
    }

    // Glyph runs always replay anti-aliased: only SVG shapes turn it off.
    fn draw_glyphs<'p, 's: 'p>(
        &'s mut self,
        font: &'p peniko::FontData,
        font_size: f32,
        _pixel_snap: anyrender::GlyphPixelSnap,
        normalized_coords: &'p [NormalizedCoord],
        _embolden: kurbo::Vec2,
        _style: impl Into<StyleRef<'p>>,
        brush: impl Into<PaintRef<'p>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = AnyGlyph> + Clone,
        _anti_aliasing: AntiAliasing,
    ) {
        let paint_ref: PaintRef<'p> = brush.into();
        if matches!(paint_ref, Paint::Pattern(_)) && self.pattern_depth >= MAX_PATTERN_DEPTH {
            return;
        }
        let font_id = self.record_font(font, normalized_coords);
        let mut collected = std::mem::take(&mut self.glyph_scratch);
        collected.clear();
        collected.extend(glyphs);
        // Text given for this run applies to it alone.
        let mut text_ranges = std::mem::take(&mut self.pending_text_ranges);
        let has_text = !text_ranges.is_empty() && text_ranges.len() == collected.len();
        if collected.is_empty() {
            self.glyph_scratch = collected;
            text_ranges.clear();
            self.pending_text_ranges = text_ranges;
            return;
        }
        if self.extract_glyph_outlines {
            let stable = self.font_stable_hash(font_id);
            let mut fresh: Vec<u32> = Vec::new();
            {
                let bits = self.glyph_seen.bits_for(stable);
                for g in &collected {
                    if !GlyphSeen::is_marked(bits, g.id) {
                        fresh.push(g.id);
                    }
                }
            }
            #[cfg(test)]
            trip_test_paint_panic("before_record");
            for &gid in &fresh {
                self.record_glyph_outline(font, normalized_coords, font_id, gid);
            }
            if !fresh.is_empty() {
                let bits = self.glyph_seen.bits_for(stable);
                for gid in fresh {
                    GlyphSeen::mark(bits, gid);
                }
            }
            #[cfg(test)]
            trip_test_paint_panic("after_mark");
        }

        let synthetic_italic = glyph_transform.is_some_and(is_pure_skew);
        let text_run_emitted =
            if self.emit_text_runs && (glyph_transform.is_none() || synthetic_italic) {
                if let Paint::Solid(c) = &paint_ref {
                    let mut rgba = c.to_rgba8();
                    rgba.a = ((rgba.a as f32) * brush_alpha.clamp(0.0, 1.0)).round() as u8;
                    self.try_emit_text_run(
                        font,
                        font_id,
                        font_size,
                        normalized_coords,
                        transform,
                        rgba,
                        &collected,
                        synthetic_italic,
                    )
                } else {
                    false
                }
            } else {
                false
            };

        if text_run_emitted {
            self.glyph_run_count += 1;
            self.glyph_count += collected.len() as u64;
            self.glyph_scratch = collected;
            return;
        }

        if has_text {
            self.tag_untracked(TAG_GLYPH_TEXT);
            let text = std::mem::take(&mut self.pending_text);
            self.w_u32(text.len() as u32);
            self.buf.extend_from_slice(text.as_bytes());
            self.pending_text = text;
            self.w_u32(text_ranges.len() as u32);
            for &(start, end) in &text_ranges {
                self.w_u32(start);
                self.w_u32(end);
            }
        }
        text_ranges.clear();
        self.pending_text_ranges = text_ranges;

        let first_y_bits = collected[0].y.to_bits();
        let compact = collected
            .iter()
            .all(|g| g.id <= u16::MAX as u32 && g.y.to_bits() == first_y_bits);
        self.tag(
            if compact {
                TAG_GLYPH_RUN_COMPACT
            } else {
                TAG_GLYPH_RUN
            },
            OP_GLYPH_RUN,
        );
        self.w_u32(font_id);
        self.w_f32(font_size);

        let coord_len = normalized_coords.len().min(u16::MAX as usize) as u16;
        self.w_u16(coord_len);
        for c in &normalized_coords[..coord_len as usize] {
            self.w_i16(*c);
        }

        let combined = if let Some(gt) = glyph_transform {
            let c = gt.as_coeffs();
            let uniform_y = collected
                .first()
                .map(|g| g.y)
                .filter(|y| collected.iter().all(|g| (g.y - *y).abs() < 1e-6));
            match (is_pure_skew(gt), uniform_y) {
                (true, Some(y)) => transform * Affine::translate((-(c[2] * y as f64), 0.0)) * gt,
                _ => transform * gt,
            }
        } else {
            transform
        };
        self.w_transform(combined);

        match &paint_ref {
            Paint::Solid(c) => {
                let mut rgba = c.to_rgba8();
                rgba.a = ((rgba.a as f32) * brush_alpha.clamp(0.0, 1.0)).round() as u8;
                self.w_solid_paint(rgba);
            }
            // Non-solid glyph brushes ignore `brush_alpha`: no caller passes
            // `brush_alpha < 1.0` with a Pattern or Gradient paint.
            _ => self.w_paint(&paint_ref, affine_scale(transform), affine_scale(transform)),
        }

        let n = collected.len() as u32;
        if compact {
            self.w_f32(collected[0].y);
            self.w_u32(n);
            for g in &collected {
                self.w_u16(g.id as u16);
                self.w_f32(g.x);
            }
        } else {
            self.w_u32(n);
            for g in &collected {
                self.w_u32(g.id);
                self.w_f32(g.x);
                self.w_f32(g.y);
            }
        }
        self.glyph_run_count += 1;
        self.glyph_count += collected.len() as u64;
        self.glyph_scratch = collected;
    }

    fn draw_box_shadow(
        &mut self,
        transform: Affine,
        box_shape: &NonUniformRoundedRect,
        offset: Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: BoxShadowKind,
    ) {
        self.tag(TAG_BOX_SHADOW, OP_BOX_SHADOW);
        self.w_transform(transform);
        let r = box_shape.rect;
        for v in [r.x0, r.y0, r.x1, r.y1] {
            self.w_f32(v as f32);
        }
        let radii = box_shape.radii;
        for v in [
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ] {
            self.w_f32(v.x as f32);
            self.w_f32(v.y as f32);
        }
        self.w_f32(offset.x as f32);
        self.w_f32(offset.y as f32);
        self.w_f32(spread as f32);
        self.w_f32(std_dev as f32);
        self.w_rgba8(color.to_rgba8());
        self.w_u8(match kind {
            BoxShadowKind::Outset => 0,
            BoxShadowKind::OutsetUnclipped => 1,
            BoxShadowKind::Inset => 2,
        });
    }
}

fn rect_fold_matches_transform(transform: Affine, rx0: f32, ry0: f32, rx1: f32, ry1: f32) -> bool {
    const EPS: f64 = 1e-3;
    let c = transform.as_coeffs();
    let w = (rx1 - rx0).abs() as f64;
    let h = (ry1 - ry0).abs() as f64;
    let axis_aligned = c[1].abs() * w <= EPS && c[2].abs() * h <= EPS;
    let quarter_turn = c[0].abs() * w <= EPS && c[3].abs() * h <= EPS;
    axis_aligned || quarter_turn
}

fn els_as_axis_aligned_rect(els: &[(u8, [f32; 6])]) -> Option<(f32, f32, f32, f32)> {
    let mut corners = [(0.0f32, 0.0f32); 4];
    let mut n = 0usize;
    let mut closed = false;
    for &(tag, c) in els {
        match tag {
            PATH_MOVE if n == 0 => {
                corners[0] = (c[0], c[1]);
                n = 1;
            }
            PATH_LINE if n > 0 && n < 4 => {
                corners[n] = (c[0], c[1]);
                n += 1;
            }
            PATH_LINE if n == 4 && c[0] == corners[0].0 && c[1] == corners[0].1 => {
                closed = true;
            }
            PATH_CLOSE if n == 4 => {
                closed = true;
            }
            _ => return None,
        }
    }
    if n != 4 || !closed {
        return None;
    }
    for i in 0..4 {
        for j in (i + 1)..4 {
            if corners[i] == corners[j] {
                return None;
            }
        }
    }
    let mut prev_horizontal = None;
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) & 3];
        let horizontal = a.1 == b.1;
        let vertical = a.0 == b.0;
        if horizontal == vertical || prev_horizontal == Some(horizontal) {
            return None;
        }
        prev_horizontal = Some(horizontal);
    }
    let mut min_x = corners[0].0;
    let mut max_x = corners[0].0;
    let mut min_y = corners[0].1;
    let mut max_y = corners[0].1;
    for &(x, y) in &corners[1..] {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    Some((min_x, min_y, max_x, max_y))
}

fn write_resource_entry_header(
    out: &mut Vec<u8>,
    hash: u64,
    width: u32,
    height: u32,
    kind: u8,
    format: u8,
) -> usize {
    debug_assert_eq!(
        18 + RESOURCE_ENTRY_RESERVED_BYTES + 4,
        RESOURCE_ENTRY_HEADER_BYTES
    );
    let mut header = [0u8; RESOURCE_ENTRY_HEADER_BYTES];
    header[0..8].copy_from_slice(&hash.to_le_bytes());
    header[8..12].copy_from_slice(&width.to_le_bytes());
    header[12..16].copy_from_slice(&height.to_le_bytes());
    header[16] = kind;
    header[17] = format;
    out.extend_from_slice(&header);
    out.len() - 4
}

#[inline(never)]
fn write_resource_entry(
    out: &mut Vec<u8>,
    hash: u64,
    width: u32,
    height: u32,
    kind: u8,
    format: u8,
    payload: &[u8],
) {
    let len_pos = write_resource_entry_header(out, hash, width, height, kind, format);
    if let Some(slot) = out.get_mut(len_pos..len_pos + 4) {
        slot.copy_from_slice(&(payload.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(payload);
}

#[inline(never)]
fn write_image_entry(out: &mut Vec<u8>, hash: u64, info: &ImageInfo) {
    if info.format == IMAGE_FORMAT_QOI_PENDING || info.format == IMAGE_FORMAT_QUAD2X2_PENDING {
        let target_format = if info.format == IMAGE_FORMAT_QUAD2X2_PENDING {
            IMAGE_FORMAT_QUAD2X2
        } else {
            IMAGE_FORMAT_QOI
        };
        let entry_start = out.len();
        let len_pos = write_resource_entry_header(
            out,
            hash,
            info.width,
            info.height,
            RES_KIND_IMAGE,
            target_format,
        );
        let rgba = info.wire_bytes.data();
        let ok = if target_format == IMAGE_FORMAT_QUAD2X2 {
            encode_quad2x2_rgba_into(rgba, info.width, info.height, out)
        } else {
            encode_qoi_rgba_into(rgba, info.width, info.height, out)
        };
        if ok {
            let payload_len = (out.len() - entry_start - RESOURCE_ENTRY_HEADER_BYTES) as u32;
            if let Some(slot) = out.get_mut(len_pos..len_pos + 4) {
                slot.copy_from_slice(&payload_len.to_le_bytes());
            }
        } else {
            out.truncate(entry_start);
            write_resource_entry(out, hash, info.width, info.height, RES_KIND_IMAGE, 0, rgba);
        }
        return;
    }
    let mut hint = [0u8; IMAGE_REF_HINT_BYTES];
    let payload: &[u8] = match info.format {
        0 | IMAGE_FORMAT_QOI | IMAGE_FORMAT_QUAD2X2 => info.wire_bytes.data(),
        2 | IMAGE_FORMAT_ENGINE_REF => {
            hint[0..4].copy_from_slice(&info.needed_w.to_le_bytes());
            hint[4..8].copy_from_slice(&info.needed_h.to_le_bytes());
            &hint
        }
        _ => &[],
    };
    write_resource_entry(
        out,
        hash,
        info.width,
        info.height,
        RES_KIND_IMAGE,
        info.format,
        payload,
    );
}

fn extract_font_upem(font: &peniko::FontData) -> Option<u16> {
    use skrifa::raw::{FontRef, TableProvider};
    let bytes = font.data.data();
    let font_ref = FontRef::from_index(bytes, font.index).ok()?;
    let head = font_ref.head().ok()?;
    let _maxp = font_ref.maxp().ok()?;
    Some(head.units_per_em())
}

pub fn extract_font_metrics(font_bytes: &[u8], font_index: u32) -> Option<Vec<u8>> {
    use skrifa::instance::LocationRef;
    use skrifa::raw::FontRef;
    use skrifa::{GlyphId, MetadataProvider};
    let font_ref = FontRef::from_index(font_bytes, font_index).ok()?;
    let charmap = font_ref.charmap();
    let num_glyphs = {
        use skrifa::raw::TableProvider;
        font_ref.maxp().ok()?.num_glyphs() as u32
    };

    let mut cmap_pairs: Vec<(u32, u16)> = Vec::with_capacity(4096);
    for (codepoint, gid) in charmap.mappings() {
        let gid_u16 = u32::from(gid) as u16;
        if gid_u16 == 0 {
            continue;
        }
        cmap_pairs.push((codepoint, gid_u16));
    }
    cmap_pairs.sort_by_key(|(cp, _)| *cp);

    let metrics =
        font_ref.glyph_metrics(skrifa::instance::Size::unscaled(), LocationRef::default());

    let cmap_count = cmap_pairs.len() as u32;
    let cap = FONT_METRICS_HEADER_BYTES
        + (FONT_CMAP_ENTRY_BYTES * cmap_pairs.len())
        + (FONT_GLYPH_ADVANCE_BYTES * num_glyphs as usize);
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(&num_glyphs.to_le_bytes());
    out.extend_from_slice(&cmap_count.to_le_bytes());
    for (cp, gid) in &cmap_pairs {
        out.extend_from_slice(&cp.to_le_bytes());
        out.extend_from_slice(&gid.to_le_bytes());
    }
    for gid_raw in 0..num_glyphs {
        let adv = metrics.advance_width(GlyphId::new(gid_raw)).unwrap_or(0.0);
        let adv_u16 = adv.round().clamp(0.0, u16::MAX as f32) as u16;
        out.extend_from_slice(&adv_u16.to_le_bytes());
    }
    Some(out)
}

pub fn build_reverse_cmap(font_bytes: &[u8], font_index: u32) -> Option<Vec<Option<u32>>> {
    use skrifa::raw::{FontRef, TableProvider};
    use skrifa::MetadataProvider;
    let font_ref = FontRef::from_index(font_bytes, font_index).ok()?;
    let num_glyphs = font_ref.maxp().ok()?.num_glyphs() as usize;
    let mut rev: Vec<Option<u32>> = vec![None; num_glyphs];
    for (codepoint, gid) in font_ref.charmap().mappings() {
        let idx = u32::from(gid) as usize;
        if idx >= num_glyphs {
            continue;
        }
        match rev[idx] {
            None => rev[idx] = Some(codepoint),
            Some(existing) if codepoint < existing => rev[idx] = Some(codepoint),
            _ => {}
        }
    }
    Some(rev)
}

pub fn build_hmtx_advances(font_bytes: &[u8], font_index: u32) -> Option<Vec<u16>> {
    use skrifa::instance::LocationRef;
    use skrifa::raw::FontRef;
    use skrifa::raw::TableProvider;
    use skrifa::{GlyphId, MetadataProvider};
    let font_ref = FontRef::from_index(font_bytes, font_index).ok()?;
    let num_glyphs = font_ref.maxp().ok()?.num_glyphs() as u32;
    let metrics =
        font_ref.glyph_metrics(skrifa::instance::Size::unscaled(), LocationRef::default());
    let mut out = Vec::with_capacity(num_glyphs as usize);
    for gid_raw in 0..num_glyphs {
        let adv = metrics.advance_width(GlyphId::new(gid_raw)).unwrap_or(0.0);
        out.push(adv.round().clamp(0.0, u16::MAX as f32) as u16);
    }
    Some(out)
}

fn encode_webp_lossless(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    use image::codecs::webp::WebPEncoder;
    use image::{ExtendedColorType, ImageEncoder};

    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() != expected {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(rgba.len() / 4);
    let enc = WebPEncoder::new_lossless(&mut out);
    enc.write_image(rgba, width, height, ExtendedColorType::Rgba8)
        .ok()?;
    Some(out)
}

// Standard QOI tags. The low six bits carry the payload; the top two select the tag.
// QOI_OP_INDEX is 0x00, so an index chunk is just the slot byte.
pub(crate) const QOI_OP_DIFF: u8 = 0x40;
pub(crate) const QOI_OP_LUMA: u8 = 0x80;
pub(crate) const QOI_OP_RUN: u8 = 0xc0;
pub(crate) const QOI_OP_RGB: u8 = 0xfe;
pub(crate) const QOI_OP_RGBA: u8 = 0xff;
pub(crate) const QOI_TAG_MASK: u8 = 0xc0;
pub(crate) const QOI_PAYLOAD_MASK: u8 = 0x3f;
pub(crate) const QOI_HEADER_BYTES: usize = 14;
pub(crate) const QOI_END_MARKER_BYTES: usize = 8;
const QOI_MAX_RUN: u8 = 62;

// Counts consecutive pixels equal to `prev_u32` after the caller matched the first one.
// The SIMD path checks 64-byte blocks in 16-byte chunks and stops at the first mismatch.
// Returns `matched << 1 | has_mismatch`, the slice after the stopping pixel, and its value.
#[inline(always)]
fn qoi_run_scan(mut rem: &[u8], prev_u32: u32) -> (usize, &[u8], u32) {
    let mut matched = 1usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i32x4_bitmask, i32x4_eq, i32x4_splat, v128, v128_load};
        let prev_v = i32x4_splat(prev_u32 as i32);
        while let Some((chunk, tail)) = rem.split_first_chunk::<64>() {
            let px = chunk.as_chunks::<4>().0;
            for base in [0usize, 4, 8, 12] {
                // SAFETY: chunk is 64 bytes and base <= 12, so base * 4 + 16 <= 64.
                let v: v128 = unsafe { v128_load(chunk.as_ptr().add(base * 4).cast()) };
                let mask = i32x4_bitmask(i32x4_eq(v, prev_v));
                if mask != 0b1111 {
                    let k = (mask.trailing_ones() as usize) & 3;
                    matched += base + k;
                    let value = u32::from_le_bytes(px[(base + k) & 15]);
                    return ((matched << 1) | 1, &rem[(base + k + 1) * 4..], value);
                }
            }
            matched += 16;
            rem = tail;
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let prev64 = (prev_u32 as u64) | ((prev_u32 as u64) << 32);
        while let Some((chunk, tail)) = rem.split_first_chunk::<16>() {
            let ws = chunk.as_chunks::<8>().0;
            let a = u64::from_le_bytes(ws[0]);
            let b = u64::from_le_bytes(ws[1]);
            if ((a ^ prev64) | (b ^ prev64)) != 0 {
                break;
            }
            matched += 4;
            rem = tail;
        }
    }
    while let Some((px, tail)) = rem.split_first_chunk::<4>() {
        let value = u32::from_le_bytes(*px);
        if value != prev_u32 {
            return ((matched << 1) | 1, tail, value);
        }
        matched += 1;
        rem = tail;
    }
    (matched << 1, rem, 0)
}

#[inline(always)]
fn write_qoi_run_ptr(base: *mut u8, written: usize, rem: usize, limit: usize) -> Option<usize> {
    let max_run = QOI_MAX_RUN as usize;
    let full = rem / max_run;
    let tail = rem % max_run;
    let run_bytes = full + usize::from(tail > 0);
    if written > limit || run_bytes > limit - written {
        return None;
    }
    // SAFETY: full + (tail > 0) == run_bytes <= limit - written, so every store stays
    // inside the limit + 8 bytes reserved at base.
    unsafe {
        core::ptr::write_bytes(base.add(written), QOI_OP_RUN | (QOI_MAX_RUN - 1), full);
        if tail > 0 {
            *base.add(written + full) = QOI_OP_RUN | (tail as u8 - 1);
        }
    }
    Some(written + run_bytes)
}

#[inline(always)]
fn encode_qoi_pixel(
    base: *mut u8,
    written: usize,
    limit: usize,
    px_u32: u32,
    prev_u32: u32,
    index: &mut [u32; 64],
) -> Option<usize> {
    if written > limit {
        return None;
    }
    let r = px_u32 as u8;
    let g = (px_u32 >> 8) as u8;
    let b = (px_u32 >> 16) as u8;
    let slot = ((px_u32 & 0xff) * 3
        + ((px_u32 >> 8) & 0xff) * 5
        + ((px_u32 >> 16) & 0xff) * 7
        + (px_u32 >> 24) * 11) as usize
        & 63;
    if index[slot] == px_u32 {
        // SAFETY: written <= limit and base reserves limit + 8 bytes, so 1 byte fits.
        unsafe {
            *base.add(written) = slot as u8;
        }
        return Some(written + 1);
    }
    index[slot] = px_u32;
    if (px_u32 ^ prev_u32) >= 0x0100_0000 {
        // SAFETY: written <= limit and base reserves limit + 8 bytes, so 5 bytes fit.
        unsafe {
            *base.add(written) = QOI_OP_RGBA;
            core::ptr::write_unaligned(base.add(written + 1).cast::<u32>(), px_u32.to_le());
        }
        return Some(written + 5);
    }
    // Deltas wrap like the reference encoder, so 255 -> 0 costs one byte, not four.
    let dr = r.wrapping_sub(prev_u32 as u8);
    let dg = g.wrapping_sub((prev_u32 >> 8) as u8);
    let db = b.wrapping_sub((prev_u32 >> 16) as u8);
    let dr2 = dr.wrapping_add(2);
    let dg2 = dg.wrapping_add(2);
    let db2 = db.wrapping_add(2);
    if (dr2 | dg2 | db2) < 4 {
        // Each field fits in 2 bits, so addition packs the same byte as OR.
        // SAFETY: written <= limit and base reserves limit + 8 bytes, so 1 byte fits.
        unsafe {
            *base.add(written) = QOI_OP_DIFF + (dr2 << 4) + (dg2 << 2) + db2;
        }
        return Some(written + 1);
    }
    let vg = dg.wrapping_add(32);
    let dr_dg = dr.wrapping_sub(dg).wrapping_add(8);
    let db_dg = db.wrapping_sub(dg).wrapping_add(8);
    if vg < 64 && (dr_dg | db_dg) < 16 {
        let word = (QOI_OP_LUMA | vg) as u16 | (((dr_dg << 4) | db_dg) as u16) << 8;
        // SAFETY: written <= limit and base reserves limit + 8 bytes, so 2 bytes fit.
        unsafe {
            core::ptr::write_unaligned(base.add(written).cast::<u16>(), word.to_le());
        }
        return Some(written + 2);
    }
    let word = (QOI_OP_RGB as u32) | (px_u32 << 8);
    // SAFETY: written <= limit and base reserves limit + 8 bytes, so 4 bytes fit.
    unsafe {
        core::ptr::write_unaligned(base.add(written).cast::<u32>(), word.to_le());
    }
    Some(written + 4)
}

/// Appends QOI bytes for RGBA8 pixels to `out`, or leaves it untouched and returns false.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
#[inline(never)]
pub(crate) fn encode_qoi_rgba_into(
    rgba: &[u8],
    width: u32,
    height: u32,
    out: &mut Vec<u8>,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(px_bytes) = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4))
    else {
        return false;
    };
    if px_bytes != rgba.len() {
        return false;
    }
    let limit = rgba.len() / 4 * 3;
    // A header longer than `limit` can never pass the first in-loop check.
    if limit < QOI_HEADER_BYTES {
        return false;
    }
    let start = out.len();
    out.reserve(limit + QOI_END_MARKER_BYTES);
    let mut index = [0u32; 64];
    // SAFETY: reserve guarantees capacity - start >= limit + 8, so start is in bounds.
    let base = unsafe { out.as_mut_ptr().add(start) };
    let mut header = [0u8; QOI_HEADER_BYTES];
    header[0..4].copy_from_slice(b"qoif");
    header[4..8].copy_from_slice(&width.to_be_bytes());
    header[8..12].copy_from_slice(&height.to_be_bytes());
    header[12] = 4;
    header[13] = 0;
    // SAFETY: base has limit + 8 >= QOI_HEADER_BYTES reserved bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(header.as_ptr(), base, QOI_HEADER_BYTES);
    }
    let mut written = QOI_HEADER_BYTES;
    let mut prev_u32 = u32::from_le_bytes([0, 0, 0, 255]);
    let mut rest = rgba;
    let Some((px, tail)) = rest.split_first_chunk::<4>() else {
        return false;
    };
    rest = tail;
    let mut current = u32::from_le_bytes(*px);
    loop {
        if current == prev_u32 {
            // Duplicate pairs are common, so resolve a single repeat without SIMD setup.
            let mut scan = rest;
            let mut matched_bonus = 0usize;
            let next_pixel = rest
                .split_first_chunk::<4>()
                .map(|(px, tail)| (u32::from_le_bytes(*px), tail));
            match next_pixel {
                Some((value, tail)) if value != prev_u32 => {
                    rest = tail;
                    if written >= limit {
                        return false;
                    }
                    // SAFETY: written < limit and base reserves limit + 8 bytes, so 1 byte fits.
                    unsafe {
                        *base.add(written) = QOI_OP_RUN;
                    }
                    written += 1;
                    current = value;
                }
                next => {
                    if let Some((_, tail)) = next {
                        scan = tail;
                        matched_bonus = 2;
                    }
                    let (n, next_rest, value) = qoi_run_scan(scan, prev_u32);
                    rest = next_rest;
                    let Some(next_written) =
                        write_qoi_run_ptr(base, written, (n + matched_bonus) >> 1, limit)
                    else {
                        return false;
                    };
                    written = next_written;
                    if n & 1 == 0 {
                        break;
                    }
                    current = value;
                }
            }
        }
        let Some(next_written) =
            encode_qoi_pixel(base, written, limit, current, prev_u32, &mut index)
        else {
            return false;
        };
        written = next_written;
        prev_u32 = current;
        let Some((px, tail)) = rest.split_first_chunk::<4>() else {
            break;
        };
        rest = tail;
        current = u32::from_le_bytes(*px);
    }
    if written > limit {
        return false;
    }
    // SAFETY: written <= limit and base reserves limit + 8 bytes, so 8 bytes fit.
    unsafe {
        core::ptr::copy_nonoverlapping(
            [0u8, 0, 0, 0, 0, 0, 0, 1].as_ptr(),
            base.add(written),
            QOI_END_MARKER_BYTES,
        );
    }
    written += QOI_END_MARKER_BYTES;
    // SAFETY: written <= limit + 8 fits capacity, and header, op, and marker writes
    // initialized every byte in start..start + written.
    unsafe {
        out.set_len(start + written);
    }
    true
}

/// Encodes RGBA8 pixels as QOI, or `None` when it cannot beat three quarters of raw.
#[cfg(test)]
pub(crate) fn encode_qoi_rgba(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    if encode_qoi_rgba_into(rgba, width, height, &mut out) {
        Some(out)
    } else {
        None
    }
}

#[inline]
fn row_all_equal_px(row: &[u8], px: u32) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i32x4_all_true, u32x4_eq, u32x4_splat, v128_load};
        let target = u32x4_splat(px);
        let chunks = row.len() / 16;
        let ptr = row.as_ptr();
        for i in 0..chunks {
            // SAFETY: i * 16 + 16 <= row.len().
            let v = unsafe { v128_load(ptr.add(i * 16).cast()) };
            if !i32x4_all_true(u32x4_eq(v, target)) {
                return false;
            }
        }
        let px_bytes = px.to_ne_bytes();
        for c in row[chunks * 16..].chunks_exact(4) {
            if c != px_bytes {
                return false;
            }
        }
        true
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let px_bytes = px.to_ne_bytes();
        row.chunks_exact(4).all(|c| c == px_bytes)
    }
}

/// Encodes RGBA8 as 2x2 quad-dedup with solid 2-row band shortcut (`KSQ2`).
/// Returns `false` and restores `out` when output exceeds 75% of raw size.
#[inline(never)]
pub(crate) fn encode_quad2x2_rgba_into(
    rgba: &[u8],
    width: u32,
    height: u32,
    out: &mut Vec<u8>,
) -> bool {
    let w = width as usize;
    let h = height as usize;
    if w < 2 || h < 2 {
        return false;
    }
    let expected = match w.checked_mul(h).and_then(|p| p.checked_mul(4)) {
        Some(n) => n,
        None => return false,
    };
    if rgba.len() != expected {
        return false;
    }
    let max_encoded = expected / 4 * 3;
    let start = out.len();
    out.extend_from_slice(b"KSQ2");
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());

    let row_stride = w * 4;
    let quad_rows = h / 2;
    let quad_cols = w / 2;
    let full_mask_bytes = quad_cols / 8;
    let tail_quads = quad_cols % 8;
    let mask_bytes = quad_cols.div_ceil(8);
    let odd_w = (w & 1) != 0;

    for qy in 0..quad_rows {
        let row0 = &rgba[(qy * 2) * row_stride..(qy * 2 + 1) * row_stride];
        let row1 = &rgba[(qy * 2 + 1) * row_stride..(qy * 2 + 2) * row_stride];
        let first_px = u32::from_ne_bytes([row0[0], row0[1], row0[2], row0[3]]);
        if row_all_equal_px(row0, first_px) && row_all_equal_px(row1, first_px) {
            out.push(0x00);
            out.extend_from_slice(&row0[0..4]);
            if out.len() - start > max_encoded {
                out.truncate(start);
                return false;
            }
            continue;
        }
        out.push(0x01);
        let mask_pos = out.len();
        out.resize(mask_pos + mask_bytes, 0);

        for mb in 0..full_mask_bytes {
            let x_base = mb * 64;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                use core::arch::wasm32::{
                    i32x4_bitmask, i32x4_shuffle, i64x2_shuffle, u32x4_eq, v128, v128_and,
                    v128_load, v128_store,
                };
                #[inline(always)]
                fn pair_mask(t: v128, b: v128) -> u8 {
                    let eq_v = u32x4_eq(t, b);
                    let eq_h = u32x4_eq(t, i32x4_shuffle::<1, 0, 3, 2>(t, t));
                    let m = i32x4_bitmask(v128_and(eq_v, eq_h));
                    ((m & 0b0011 == 0b0011) as u8) | (((m & 0b1100 == 0b1100) as u8) << 1)
                }
                // SAFETY: x_base + 64 <= full_mask_bytes * 64 <= quad_cols * 8 <= row_stride.
                let (t0, t1, t2, t3, b0, b1, b2, b3) = unsafe {
                    let p0 = row0.as_ptr().add(x_base);
                    let p1 = row1.as_ptr().add(x_base);
                    (
                        v128_load(p0.cast()),
                        v128_load(p0.add(16).cast()),
                        v128_load(p0.add(32).cast()),
                        v128_load(p0.add(48).cast()),
                        v128_load(p1.cast()),
                        v128_load(p1.add(16).cast()),
                        v128_load(p1.add(32).cast()),
                        v128_load(p1.add(48).cast()),
                    )
                };
                let mask = pair_mask(t0, b0)
                    | (pair_mask(t1, b1) << 2)
                    | (pair_mask(t2, b2) << 4)
                    | (pair_mask(t3, b3) << 6);
                out[mask_pos + mb] = mask;
                if mask == 0xFF {
                    let p0 = i32x4_shuffle::<0, 2, 4, 6>(t0, t1);
                    let p1 = i32x4_shuffle::<0, 2, 4, 6>(t2, t3);
                    out.reserve(32);
                    let cur = out.len();
                    // SAFETY: reserved 32 bytes; both v128_store writes initialize cur..cur+32.
                    unsafe {
                        let dst = out.as_mut_ptr().add(cur);
                        v128_store(dst.cast(), p0);
                        v128_store(dst.add(16).cast(), p1);
                        out.set_len(cur + 32);
                    }
                    continue;
                }
                if mask == 0x00 {
                    out.reserve(128);
                    let cur = out.len();
                    // SAFETY: reserved 128 bytes; 8 v128_store writes initialize cur..cur+128.
                    unsafe {
                        let dst = out.as_mut_ptr().add(cur);
                        v128_store(dst.cast(), i64x2_shuffle::<0, 2>(t0, b0));
                        v128_store(dst.add(16).cast(), i64x2_shuffle::<1, 3>(t0, b0));
                        v128_store(dst.add(32).cast(), i64x2_shuffle::<0, 2>(t1, b1));
                        v128_store(dst.add(48).cast(), i64x2_shuffle::<1, 3>(t1, b1));
                        v128_store(dst.add(64).cast(), i64x2_shuffle::<0, 2>(t2, b2));
                        v128_store(dst.add(80).cast(), i64x2_shuffle::<1, 3>(t2, b2));
                        v128_store(dst.add(96).cast(), i64x2_shuffle::<0, 2>(t3, b3));
                        v128_store(dst.add(112).cast(), i64x2_shuffle::<1, 3>(t3, b3));
                        out.set_len(cur + 128);
                    }
                    continue;
                }
                for k in 0..8 {
                    let x = x_base + k * 8;
                    if (mask >> k) & 1 != 0 {
                        out.extend_from_slice(&row0[x..x + 4]);
                    } else {
                        out.extend_from_slice(&row0[x..x + 8]);
                        out.extend_from_slice(&row1[x..x + 8]);
                    }
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            {
                let mut mask = 0u8;
                for k in 0..8 {
                    let x = x_base + k * 8;
                    let tl = &row0[x..x + 4];
                    if tl == &row0[x + 4..x + 8]
                        && tl == &row1[x..x + 4]
                        && tl == &row1[x + 4..x + 8]
                    {
                        mask |= 1u8 << k;
                        out.extend_from_slice(tl);
                    } else {
                        out.extend_from_slice(&row0[x..x + 8]);
                        out.extend_from_slice(&row1[x..x + 8]);
                    }
                }
                out[mask_pos + mb] = mask;
            }
        }
        if tail_quads > 0 {
            let x_base = full_mask_bytes * 64;
            let mut mask = 0u8;
            for k in 0..tail_quads {
                let x = x_base + k * 8;
                let tl = &row0[x..x + 4];
                if tl == &row0[x + 4..x + 8] && tl == &row1[x..x + 4] && tl == &row1[x + 4..x + 8] {
                    mask |= 1u8 << k;
                    out.extend_from_slice(tl);
                } else {
                    out.extend_from_slice(&row0[x..x + 8]);
                    out.extend_from_slice(&row1[x..x + 8]);
                }
            }
            out[mask_pos + full_mask_bytes] = mask;
        }
        if odd_w {
            out.extend_from_slice(&row0[row_stride - 4..row_stride]);
            out.extend_from_slice(&row1[row_stride - 4..row_stride]);
        }
        if out.len() - start > max_encoded {
            out.truncate(start);
            return false;
        }
    }
    if (h & 1) != 0 {
        out.extend_from_slice(&rgba[(h - 1) * row_stride..]);
        if out.len() - start > max_encoded {
            out.truncate(start);
            return false;
        }
    }
    true
}

fn extract_glyph_outline(
    font: &peniko::FontData,
    coords: &[NormalizedCoord],
    glyph_id: u32,
) -> Option<Vec<u8>> {
    use skrifa::instance::{LocationRef, Size};
    use skrifa::outline::{DrawSettings, OutlinePen};
    use skrifa::raw::FontRef;
    use skrifa::{GlyphId, MetadataProvider};

    let bytes = font.data.data();
    let font_ref = FontRef::from_index(bytes, font.index).ok()?;
    let outlines = font_ref.outline_glyphs();
    let outline = outlines.get(GlyphId::new(glyph_id))?;

    struct BytePen {
        out: Vec<u8>,
        wrote_move: bool,
    }
    impl OutlinePen for BytePen {
        fn move_to(&mut self, x: f32, y: f32) {
            self.out.push(PATH_MOVE);
            self.out.extend_from_slice(&x.to_le_bytes());
            self.out.extend_from_slice(&y.to_le_bytes());
            self.wrote_move = true;
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.out.push(PATH_LINE);
            self.out.extend_from_slice(&x.to_le_bytes());
            self.out.extend_from_slice(&y.to_le_bytes());
        }
        fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
            self.out.push(PATH_QUAD);
            self.out.extend_from_slice(&cx0.to_le_bytes());
            self.out.extend_from_slice(&cy0.to_le_bytes());
            self.out.extend_from_slice(&x.to_le_bytes());
            self.out.extend_from_slice(&y.to_le_bytes());
        }
        fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
            self.out.push(PATH_CURVE);
            self.out.extend_from_slice(&cx0.to_le_bytes());
            self.out.extend_from_slice(&cy0.to_le_bytes());
            self.out.extend_from_slice(&cx1.to_le_bytes());
            self.out.extend_from_slice(&cy1.to_le_bytes());
            self.out.extend_from_slice(&x.to_le_bytes());
            self.out.extend_from_slice(&y.to_le_bytes());
        }
        fn close(&mut self) {
            self.out.push(PATH_CLOSE);
        }
    }

    let mut pen = BytePen {
        out: Vec::with_capacity(64),
        wrote_move: false,
    };
    let sk_coords: Vec<skrifa::instance::NormalizedCoord> = coords
        .iter()
        .map(|c| skrifa::instance::NormalizedCoord::from_bits(*c))
        .collect();
    let location = LocationRef::new(&sk_coords);
    let settings = DrawSettings::unhinted(Size::unscaled(), location);
    outline.draw(settings, &mut pen).ok()?;
    if !pen.wrote_move {
        return Some(Vec::new());
    }
    Some(pen.out)
}

pub(crate) fn blob_content_hash(blob_bytes: &[u8]) -> u64 {
    thread_local! {
        static BLOB_HASH_CACHE: std::cell::RefCell<HashMap<usize, u64>> =
            std::cell::RefCell::new(HashMap::new());
    }
    let ptr = blob_bytes.as_ptr() as usize;
    BLOB_HASH_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if let Some(h) = cache.get(&ptr) {
            return *h;
        }
        let h = fx_hash_u64(blob_bytes);
        cache.insert(ptr, h);
        h
    })
}

fn mix_coord_hash(blob_h: u64, coord_bytes: &[u8]) -> u64 {
    let coord_h = if coord_bytes.is_empty() {
        0
    } else {
        fx_hash_u64(coord_bytes)
    };
    let mut h = blob_h ^ coord_h.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h.wrapping_mul(0x94D0_49BB_1331_11EB)
}

pub(crate) fn affine_scale(t: Affine) -> (f64, f64) {
    let c = t.as_coeffs();
    (
        (c[0] * c[0] + c[1] * c[1]).sqrt(),
        (c[2] * c[2] + c[3] * c[3]).sqrt(),
    )
}

pub fn mix64(font_hash: u64, glyph_id: u32) -> u64 {
    let mut h = font_hash ^ (glyph_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h.wrapping_mul(0x94D0_49BB_1331_11EB)
}

pub(crate) fn font_data_key(blob_hash: u64, face_index: u32) -> u64 {
    mix64(blob_hash, face_index)
}

pub(crate) fn fx_hash_u64(bytes: &[u8]) -> u64 {
    const SEED: u64 = 0xcbf29ce484222325;
    const K: u64 = 0x100000001b3;
    let mut h: u64 = SEED;
    let mut i = 0;
    while i + 8 <= bytes.len() {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&bytes[i..i + 8]);
        let w = u64::from_le_bytes(buf);
        h = h.rotate_left(5) ^ w;
        h = h.wrapping_mul(K);
        i += 8;
    }
    for &b in &bytes[i..] {
        h = (h ^ b as u64).wrapping_mul(K);
    }
    h ^ (bytes.len() as u64)
}

// Raw RGBA hashes are recomputed during recording; font keys need stable
// cross-scene identity, so keep their hash path separate.
pub(crate) fn image_hash_u64(bytes: &[u8]) -> u64 {
    const SEED: u64 = 0xcbf29ce484222325;
    const K: u64 = 0x100000001b3;
    let step = |h: u64, w: u64| (h.rotate_left(5) ^ w).wrapping_mul(K);
    let word = |c: &[u8]| u64::from_le_bytes(std::array::from_fn(|i| c[i]));
    let mut lanes = [SEED, SEED ^ 1, SEED ^ 2, SEED ^ 3];
    let (blocks, tail) = bytes.as_chunks::<32>();
    for block in blocks {
        for (lane, w) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
            *lane = step(*lane, word(w));
        }
    }
    let mut h = lanes[1..].iter().fold(lanes[0], |h, &l| step(h, l));
    let (words, tail) = tail.as_chunks::<8>();
    for w in words {
        h = step(h, word(w));
    }
    for &b in tail {
        h = (h ^ b as u64).wrapping_mul(K);
    }
    h ^ (bytes.len() as u64)
}

/// Copies RGBA bytes and hashes them in one pass, matching `image_hash_u64` exactly.
#[inline(never)]
pub(crate) fn copy_rgba_with_hash(bytes: &[u8]) -> (Vec<u8>, u64) {
    const SEED: u64 = 0xcbf29ce484222325;
    const K: u64 = 0x100000001b3;
    let step = |h: u64, w: u64| (h.rotate_left(5) ^ w).wrapping_mul(K);
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let dst = out.as_mut_ptr();
    let mut lanes = [SEED, SEED ^ 1, SEED ^ 2, SEED ^ 3];
    let (blocks, tail) = bytes.as_chunks::<32>();
    let mut off = blocks.len() * 32;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i64x2_extract_lane, v128, v128_load, v128_store};
        let mut at = 0usize;
        for block in blocks {
            // SAFETY: `block` is exactly 32 bytes; unaligned loads are valid.
            let v0: v128 = unsafe { v128_load(block.as_ptr().cast()) };
            // SAFETY: `block.as_ptr().add(16)` points at 16 readable bytes.
            let v1: v128 = unsafe { v128_load(block.as_ptr().add(16).cast()) };
            let w0 = i64x2_extract_lane::<0>(v0) as u64;
            let w1 = i64x2_extract_lane::<1>(v0) as u64;
            let w2 = i64x2_extract_lane::<0>(v1) as u64;
            let w3 = i64x2_extract_lane::<1>(v1) as u64;
            lanes[0] = step(lanes[0], w0);
            lanes[1] = step(lanes[1], w1);
            lanes[2] = step(lanes[2], w2);
            lanes[3] = step(lanes[3], w3);
            // SAFETY: `at + 32 <= bytes.len() == out.capacity()`, and `dst` is writable.
            unsafe {
                v128_store(dst.add(at + 16).cast(), v1);
                v128_store(dst.add(at).cast(), v0);
            }
            at += 32;
        }
        let _ = at;
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut at = 0usize;
        for block in blocks {
            let ws = block.as_chunks::<8>().0;
            let w0 = u64::from_le_bytes(ws[0]);
            let w1 = u64::from_le_bytes(ws[1]);
            let w2 = u64::from_le_bytes(ws[2]);
            let w3 = u64::from_le_bytes(ws[3]);
            lanes[0] = step(lanes[0], w0);
            lanes[1] = step(lanes[1], w1);
            lanes[2] = step(lanes[2], w2);
            lanes[3] = step(lanes[3], w3);
            // SAFETY: `at + 32 <= bytes.len() == out.capacity()`, and `dst` is writable.
            unsafe {
                core::ptr::write_unaligned(dst.add(at + 8).cast::<u64>(), w1.to_le());
                core::ptr::write_unaligned(dst.add(at).cast::<u64>(), w0.to_le());
                core::ptr::write_unaligned(dst.add(at + 24).cast::<u64>(), w3.to_le());
                core::ptr::write_unaligned(dst.add(at + 16).cast::<u64>(), w2.to_le());
            }
            at += 32;
        }
    }
    let mut h = lanes[1..].iter().fold(lanes[0], |h, &l| step(h, l));
    let (words, rem) = tail.as_chunks::<8>();
    for w in words {
        let word = u64::from_le_bytes(*w);
        h = step(h, word);
        // SAFETY: `off + 8 <= bytes.len() == out.capacity()`, and `dst` is writable.
        unsafe {
            core::ptr::write_unaligned(dst.add(off).cast::<u64>(), word.to_le());
        }
        off += 8;
    }
    for &b in rem {
        h = (h ^ b as u64).wrapping_mul(K);
        // SAFETY: `off < bytes.len() == out.capacity()`, and `dst` is writable.
        unsafe {
            dst.add(off).write(b);
        }
        off += 1;
    }
    // SAFETY: the loops above initialized every byte in `0..bytes.len()`.
    unsafe {
        out.set_len(bytes.len());
    }
    (out, h ^ (bytes.len() as u64))
}

#[inline]
fn unpremul_pixel(px: &mut [u8; 4]) {
    let a = px[3];
    if a != 0 && a != 255 {
        let a32 = u32::from(a);
        for c in &mut px[..3] {
            *c = ((u32::from(*c) * 255 + a32 / 2) / a32).min(255) as u8;
        }
    }
}

fn unpremul_slice(slice: &mut [u8]) {
    let (pixels, _) = slice.as_chunks_mut::<4>();
    for px in pixels {
        unpremul_pixel(px);
    }
}

#[cold]
#[inline(never)]
fn unpremul_block_32(block: &[u8; 32]) -> [u8; 32] {
    let mut out = *block;
    unpremul_slice(&mut out);
    out
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn word_is_opaque_or_transparent(word: u64) -> bool {
    let a0 = (word >> 24) as u8;
    let a1 = (word >> 56) as u8;
    (a0 == 0 || a0 == 255) && (a1 == 0 || a1 == 255)
}

/// Copies RGBA bytes, unpremultiplies them, and hashes the result in one pass.
#[inline(never)]
pub(crate) fn copy_unpremul_rgba_with_hash(bytes: &[u8]) -> (Vec<u8>, u64) {
    const SEED: u64 = 0xcbf29ce484222325;
    const K: u64 = 0x100000001b3;
    let step = |h: u64, w: u64| (h.rotate_left(5) ^ w).wrapping_mul(K);
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let dst = out.as_mut_ptr();
    let mut lanes = [SEED, SEED ^ 1, SEED ^ 2, SEED ^ 3];
    let (blocks, tail) = bytes.as_chunks::<32>();
    let mut off = blocks.len() * 32;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            i32x4_all_true, i32x4_eq, i64x2_extract_lane, u32x4_splat, v128, v128_and, v128_load,
            v128_or, v128_store,
        };
        let a_mask = u32x4_splat(0xFF00_0000);
        let zero = u32x4_splat(0);
        let mut at = 0usize;
        for block in blocks {
            // SAFETY: `block` is exactly 32 bytes; unaligned loads are valid.
            let mut v0: v128 = unsafe { v128_load(block.as_ptr().cast()) };
            // SAFETY: `block.as_ptr().add(16)` points at 16 readable bytes.
            let mut v1: v128 = unsafe { v128_load(block.as_ptr().add(16).cast()) };
            let a0 = v128_and(v0, a_mask);
            let a1 = v128_and(v1, a_mask);
            let ok0 = v128_or(i32x4_eq(a0, zero), i32x4_eq(a0, a_mask));
            let ok1 = v128_or(i32x4_eq(a1, zero), i32x4_eq(a1, a_mask));
            if !i32x4_all_true(v128_and(ok0, ok1)) {
                let fixed = unpremul_block_32(block);
                // SAFETY: `fixed` is 32 bytes; unaligned loads are valid.
                unsafe {
                    v0 = v128_load(fixed.as_ptr().cast());
                    v1 = v128_load(fixed.as_ptr().add(16).cast());
                }
            }
            let w0 = i64x2_extract_lane::<0>(v0) as u64;
            let w1 = i64x2_extract_lane::<1>(v0) as u64;
            let w2 = i64x2_extract_lane::<0>(v1) as u64;
            let w3 = i64x2_extract_lane::<1>(v1) as u64;
            lanes[0] = step(lanes[0], w0);
            lanes[1] = step(lanes[1], w1);
            lanes[2] = step(lanes[2], w2);
            lanes[3] = step(lanes[3], w3);
            // SAFETY: `at + 32 <= bytes.len() == out.capacity()`, and `dst` is writable.
            unsafe {
                v128_store(dst.add(at + 16).cast(), v1);
                v128_store(dst.add(at).cast(), v0);
            }
            at += 32;
        }
        let _ = at;
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut at = 0usize;
        for block in blocks {
            let ws = block.as_chunks::<8>().0;
            let raw = [
                u64::from_le_bytes(ws[0]),
                u64::from_le_bytes(ws[1]),
                u64::from_le_bytes(ws[2]),
                u64::from_le_bytes(ws[3]),
            ];
            let words = if raw.iter().all(|&w| word_is_opaque_or_transparent(w)) {
                raw
            } else {
                let fixed = unpremul_block_32(block);
                let fs = fixed.as_chunks::<8>().0;
                [
                    u64::from_le_bytes(fs[0]),
                    u64::from_le_bytes(fs[1]),
                    u64::from_le_bytes(fs[2]),
                    u64::from_le_bytes(fs[3]),
                ]
            };
            lanes[0] = step(lanes[0], words[0]);
            lanes[1] = step(lanes[1], words[1]);
            lanes[2] = step(lanes[2], words[2]);
            lanes[3] = step(lanes[3], words[3]);
            // SAFETY: `at + 32 <= bytes.len() == out.capacity()`, and `dst` is writable.
            unsafe {
                core::ptr::write_unaligned(dst.add(at + 8).cast::<u64>(), words[1].to_le());
                core::ptr::write_unaligned(dst.add(at).cast::<u64>(), words[0].to_le());
                core::ptr::write_unaligned(dst.add(at + 24).cast::<u64>(), words[3].to_le());
                core::ptr::write_unaligned(dst.add(at + 16).cast::<u64>(), words[2].to_le());
            }
            at += 32;
        }
    }
    let mut tmp = [0u8; 32];
    let tail_len = tail.len();
    tmp[..tail_len].copy_from_slice(tail);
    unpremul_slice(&mut tmp[..tail_len]);
    let tail = &tmp[..tail_len];
    let mut h = lanes[1..].iter().fold(lanes[0], |h, &l| step(h, l));
    let (words, rem) = tail.as_chunks::<8>();
    for w in words {
        let word = u64::from_le_bytes(*w);
        h = step(h, word);
        // SAFETY: `off + 8 <= bytes.len() == out.capacity()`, and `dst` is writable.
        unsafe {
            core::ptr::write_unaligned(dst.add(off).cast::<u64>(), word.to_le());
        }
        off += 8;
    }
    for &b in rem {
        h = (h ^ b as u64).wrapping_mul(K);
        // SAFETY: `off < bytes.len() == out.capacity()`, and `dst` is writable.
        unsafe {
            dst.add(off).write(b);
        }
        off += 1;
    }
    // SAFETY: the loops above initialized every byte in `0..bytes.len()`.
    unsafe {
        out.set_len(bytes.len());
    }
    (out, h ^ (bytes.len() as u64))
}

type PresentedHashEntry = (usize, usize, u64, Arc<Vec<u8>>);

thread_local! {
    // Keeps the presented frame's Arc alive so its address cannot be reused while cached.
    static PRESENTED_HASH: std::cell::RefCell<Option<PresentedHashEntry>> =
        const { std::cell::RefCell::new(None) };
}

/// Remembers a presented frame's content hash so recording skips rehashing its RGBA bytes.
pub(crate) fn remember_presented_hash(ptr: usize, len: usize, hash: u64, keepalive: Arc<Vec<u8>>) {
    PRESENTED_HASH.with(|slot| {
        *slot.borrow_mut() = Some((ptr, len, hash, keepalive));
    });
}

/// Returns the remembered hash when `(ptr, len)` names the pinned presented frame.
pub(crate) fn presented_hash(ptr: usize, len: usize) -> Option<u64> {
    PRESENTED_HASH.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(p, l, _, _)| *p == ptr && *l == len)
            .map(|(_, _, hash, _)| *hash)
    })
}

/// Drops the pinned frame when its WebGL context is released.
pub(crate) fn clear_presented_hash() {
    PRESENTED_HASH.with(|slot| {
        slot.borrow_mut().take();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyrender::PaintScene as _;
    use kurbo::Rect;

    #[test]
    fn pattern_fills_tile_only_the_visible_area() {
        let mut tile_scene = anyrender::recording::Scene::new();
        tile_scene.fill(
            PenikoFill::NonZero,
            Affine::IDENTITY,
            Color::BLACK,
            None,
            &Rect::new(0.0, 0.0, 5.0, 5.0),
            AntiAliasing::Enabled,
        );
        let pattern = anyrender::Pattern::new(tile_scene, Rect::new(0.0, 0.0, 10.0, 10.0));
        let fill_tall_box = |scene: &mut RecordingScene| {
            let tall = Rect::new(0.0, 0.0, 1280.0, 20_000.0);
            let aa = AntiAliasing::Enabled;
            scene.fill(
                PenikoFill::NonZero,
                Affine::IDENTITY,
                &pattern,
                None,
                &tall,
                aa,
            );
            scene.op_count()
        };
        let mut culled = RecordingScene::new();
        culled.set_viewport(1280, 720, 0, 0);
        let mut unbounded = RecordingScene::new();
        // KSC0 v19 encodes Pattern fills directly as a single PAINT_PATTERN op instead of
        // expanding tiles into thousands of ops, regardless of viewport bounds.
        let (culled_ops, unbounded_ops) =
            (fill_tall_box(&mut culled), fill_tall_box(&mut unbounded));
        assert_eq!(culled_ops, 1);
        assert_eq!(unbounded_ops, 1);
    }

    #[test]
    fn pattern_outer_scale_reaches_nested_image_decode_hint() {
        let (w, h) = (4096u32, 8u32);
        let image = peniko::ImageData {
            data: Blob::from(vec![0u8; 16]),
            format: peniko::ImageFormat::Rgba8,
            alpha_type: peniko::ImageAlphaType::Alpha,
            width: w,
            height: h,
        };
        let brush = peniko::ImageBrush::new(image);
        let mut tile_scene = anyrender::recording::Scene::new();
        tile_scene.fill(
            PenikoFill::NonZero,
            Affine::scale(0.25),
            brush.as_ref(),
            None,
            &Rect::new(0.0, 0.0, w as f64, h as f64),
            AntiAliasing::Enabled,
        );
        let pattern = anyrender::Pattern::new(tile_scene, Rect::new(0.0, 0.0, 1024.0, 2.0));
        let hint = |transform: Affine, brush_transform: Option<Affine>| {
            let mut rec = RecordingScene::for_replay();
            rec.set_viewport(64, 64, 0, 0);
            rec.fill(
                PenikoFill::NonZero,
                transform,
                &pattern,
                brush_transform,
                &Rect::new(0.0, 0.0, 64.0, 64.0),
                AntiAliasing::Enabled,
            );
            let hints = rec.drain_image_needed();
            assert_eq!(hints.len(), 1);
            (hints[0].1, hints[0].2)
        };
        assert_eq!(hint(Affine::IDENTITY, None), (1024, 2));
        assert_eq!(hint(Affine::scale(2.0), None), (2048, 4));
        assert_eq!(hint(Affine::IDENTITY, Some(Affine::scale(2.0))), (2048, 4));
    }

    #[test]
    fn copy_rgba_with_hash_matches_hash_and_bytes() {
        for len in [0usize, 1, 3, 7, 8, 15, 31, 32, 33, 64, 100] {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let (copied, hash) = copy_rgba_with_hash(&bytes);
            assert_eq!(copied, bytes, "len {len}");
            assert_eq!(hash, image_hash_u64(&bytes), "len {len}");
        }
    }

    #[test]
    fn copy_unpremul_rgba_with_hash_matches_reference_and_hash() {
        fn reference_unpremul(bytes: &[u8]) -> Vec<u8> {
            let mut out = bytes.to_vec();
            for px in out.chunks_exact_mut(4) {
                let a = px[3];
                if a == 0 || a == 255 {
                    continue;
                }
                let a32 = u32::from(a);
                for c in &mut px[..3] {
                    *c = ((u32::from(*c) * 255 + a32 / 2) / a32).min(255) as u8;
                }
            }
            out
        }
        fn opaque(_: usize) -> u8 {
            255
        }
        fn transparent(_: usize) -> u8 {
            0
        }
        fn mixed_alpha(i: usize) -> u8 {
            [255u8, 0, 128, 1, 254, 63, 192][i % 7]
        }
        fn all_alphas(i: usize) -> u8 {
            (i % 256) as u8
        }
        fn build(len: usize, alpha: fn(usize) -> u8) -> Vec<u8> {
            (0..len)
                .map(|i| match i % 4 {
                    3 => alpha(i / 4),
                    c => ((i * 37 + c * 53 + 11) % 256) as u8,
                })
                .collect()
        }
        let mut cases = vec![Vec::new()];
        for len in [4usize, 32, 36, 128, 140] {
            cases.push(build(len, opaque));
            cases.push(build(len, transparent));
            cases.push(build(len, mixed_alpha));
        }
        for len in [1usize, 3, 5, 31, 33, 37, 141] {
            cases.push(build(len, mixed_alpha));
        }
        cases.push(build(256 * 4 + 4, all_alphas));
        for bytes in cases {
            let expected = reference_unpremul(&bytes);
            let (copied, hash) = copy_unpremul_rgba_with_hash(&bytes);
            assert_eq!(copied, expected, "len {}", bytes.len());
            assert_eq!(hash, image_hash_u64(&expected), "len {}", bytes.len());
        }
    }

    #[test]
    fn image_hash_separates_bytes_lengths_and_lanes() {
        let bytes: Vec<u8> = (0..100u32).map(|i| (i * 37 + 11) as u8).collect();
        let base = image_hash_u64(&bytes);
        assert_eq!(base, image_hash_u64(&bytes.clone()));
        let mut seen = std::collections::HashSet::new();
        for len in 0..=bytes.len() {
            assert!(seen.insert(image_hash_u64(&bytes[..len])), "length {len}");
        }
        for i in 0..bytes.len() {
            let mut flipped = bytes.clone();
            flipped[i] ^= 1;
            assert_ne!(image_hash_u64(&flipped), base, "byte {i}");
        }
        let mut swapped = bytes.clone();
        let (a, b) = swapped.split_at_mut(8);
        a.swap_with_slice(&mut b[..8]);
        assert_ne!(image_hash_u64(&swapped), base);
    }

    #[test]
    fn raw_image_transport_falls_back_to_webp_before_the_rpc_limit() {
        for sides in [vec![3072], vec![2048, 2048, 2048]] {
            let mut scene = RecordingScene::for_replay();
            scene.raw_images = true;
            scene.set_viewport(64, 64, 0, 0);
            for (i, side) in sides.iter().enumerate() {
                let pixels = [i as u8, 80, 160, 255].repeat((*side * *side) as usize);
                let image = peniko::ImageData {
                    data: Blob::from(pixels),
                    format: peniko::ImageFormat::Rgba8,
                    alpha_type: peniko::ImageAlphaType::Alpha,
                    width: *side,
                    height: *side,
                };
                let brush = peniko::ImageBrush::new(image);
                scene.fill(
                    PenikoFill::NonZero,
                    Affine::IDENTITY,
                    brush.as_ref(),
                    None,
                    &Rect::new(0.0, 0.0, 64.0, 64.0),
                    AntiAliasing::Enabled,
                );
            }
            let encoded = scene.drain_rbi_images();
            assert_eq!(encoded.len(), if sides.len() == 1 { 1 } else { 2 });
            for (_, info) in encoded {
                assert_eq!(info.format, 1);
                let decoded = image::load_from_memory(info.wire_bytes.data()).unwrap();
                assert_eq!(decoded.width(), info.width);
                assert_eq!(decoded.height(), info.height);
            }
            let bytes = scene.finish_framed();
            assert!(bytes.len() < 32 * 1024 * 1024);
            let header = crate::paint::scene_decode::parse_header(&bytes).unwrap();
            let resources = crate::paint::scene_decode::parse_resources(&bytes, &header).unwrap();
            assert_eq!(
                resources
                    .by_hash
                    .values()
                    .filter(|r| matches!(r.format, 0 | IMAGE_FORMAT_QOI))
                    .count(),
                if sides.len() == 1 { 0 } else { 1 },
            );
        }
    }

    #[test]
    fn font_caches_stop_growing_at_the_cap() {
        let mut seen = GlyphSeen::default();
        for font in 0..(MAX_CACHED_FONTS as u64 * 4) {
            GlyphSeen::mark(seen.bits_for(font), 42);
            assert!(seen.fonts.len() <= MAX_CACHED_FONTS);
        }
        assert!(!seen.fonts.contains_key(&0));
    }

    #[test]
    fn revisiting_a_cached_font_does_not_evict() {
        let mut seen = GlyphSeen::default();
        for font in 0..MAX_CACHED_FONTS as u64 {
            GlyphSeen::mark(seen.bits_for(font), 42);
        }
        assert_eq!(seen.fonts.len(), MAX_CACHED_FONTS);
        for font in 0..MAX_CACHED_FONTS as u64 {
            GlyphSeen::mark(seen.bits_for(font), 43);
        }
        assert_eq!(seen.fonts.len(), MAX_CACHED_FONTS);
    }

    #[test]
    fn only_a_horizontal_shear_reads_as_synthetic_oblique() {
        assert!(is_pure_skew(Affine::new([1.0, 0.0, 0.2126, 1.0, 0.0, 0.0])));

        assert!(!is_pure_skew(Affine::IDENTITY), "no shear is not oblique");
        assert!(
            !is_pure_skew(Affine::rotate(0.2)),
            "a rotation needs per-glyph placement, not a flag"
        );
        assert!(
            !is_pure_skew(Affine::new([2.0, 0.0, 0.2, 1.0, 0.0, 0.0])),
            "a scale changes advances the reshaper would have to redo"
        );
        assert!(
            !is_pure_skew(Affine::new([1.0, 0.0, 0.2, 1.0, 5.0, 0.0])),
            "a translate moves the baseline the run start already carries"
        );
        assert!(
            !is_pure_skew(Affine::new([1.0, 0.3, 0.2, 1.0, 0.0, 0.0])),
            "a vertical shear is not something a terminal can drop"
        );
    }

    fn qoi_pattern(w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for y in 0..h {
            for x in 0..w {
                out.extend_from_slice(&pixel(x, y));
            }
        }
        out
    }

    fn noise_pixels(len: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 33) as u8
            })
            .collect()
    }

    fn assert_qoi_round_trip(rgba: &[u8], w: u32, h: u32) {
        let qoi = encode_qoi_rgba(rgba, w, h).expect("pattern should compress");
        let decoded = crate::paint::scene_replay::decode_qoi_rgba(&qoi, w, h).expect("decode");
        assert_eq!(decoded, rgba, "{w}x{h} must round-trip bit-exactly");
    }

    fn write_reference_qoi_delta(out: &mut Vec<u8>, pos: &mut usize, px_u32: u32, prev: u32) {
        let r = px_u32 as u8;
        let g = (px_u32 >> 8) as u8;
        let b = (px_u32 >> 16) as u8;
        let a = (px_u32 >> 24) as u8;
        let pr = prev as u8;
        let pg = (prev >> 8) as u8;
        let pb = (prev >> 16) as u8;
        let pa = (prev >> 24) as u8;
        if a != pa {
            out.extend_from_slice(&[QOI_OP_RGBA, r, g, b, a]);
            *pos += 5;
            return;
        }
        let dr = r.wrapping_sub(pr);
        let dg = g.wrapping_sub(pg);
        let db = b.wrapping_sub(pb);
        let dr2 = dr.wrapping_add(2);
        let dg2 = dg.wrapping_add(2);
        let db2 = db.wrapping_add(2);
        if (dr2 | dg2 | db2) < 4 {
            out.push(QOI_OP_DIFF | (dr2 << 4) | (dg2 << 2) | db2);
            *pos += 1;
            return;
        }
        let vg = dg.wrapping_add(32);
        let dr_dg = dr.wrapping_sub(dg).wrapping_add(8);
        let db_dg = db.wrapping_sub(dg).wrapping_add(8);
        if vg < 64 && (dr_dg | db_dg) < 16 {
            out.push(QOI_OP_LUMA | vg);
            out.push((dr_dg << 4) | db_dg);
            *pos += 2;
        } else {
            out.extend_from_slice(&[QOI_OP_RGB, r, g, b]);
            *pos += 4;
        }
    }

    fn reference_qoi_rgba(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
        if width == 0 || height == 0 {
            return None;
        }
        let px_bytes = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)?;
        if px_bytes != rgba.len() {
            return None;
        }
        let limit = rgba.len() / 4 * 3;
        if limit < QOI_HEADER_BYTES {
            return None;
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"qoif");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[4, 0]);
        let mut pos = QOI_HEADER_BYTES;
        let mut index = [0u32; 64];
        let mut prev = u32::from_le_bytes([0, 0, 0, 255]);
        let mut run = 0u8;
        let mut rest = rgba;
        while let Some((px, tail)) = rest.split_first_chunk::<4>() {
            let px_u32 = u32::from_le_bytes(*px);
            rest = tail;
            if px_u32 == prev {
                run += 1;
                if run == QOI_MAX_RUN {
                    out.push(QOI_OP_RUN | (run - 1));
                    pos += 1;
                    run = 0;
                }
                continue;
            }
            let slot = ((px_u32 & 0xff) * 3
                + ((px_u32 >> 8) & 0xff) * 5
                + ((px_u32 >> 16) & 0xff) * 7
                + (px_u32 >> 24) * 11) as usize
                & 63;
            if run > 0 {
                out.push(QOI_OP_RUN | (run - 1));
                pos += 1;
                run = 0;
            }
            if index[slot] == px_u32 {
                out.push(slot as u8);
                pos += 1;
            } else {
                index[slot] = px_u32;
                write_reference_qoi_delta(&mut out, &mut pos, px_u32, prev);
            }
            prev = px_u32;
        }
        if run > 0 {
            out.push(QOI_OP_RUN | (run - 1));
            pos += 1;
        }
        if pos > limit {
            return None;
        }
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        Some(out)
    }

    fn qoi_opcode_counts(qoi: &[u8]) -> [usize; 6] {
        let mut counts = [0usize; 6];
        let mut i = QOI_HEADER_BYTES;
        let end = qoi.len() - QOI_END_MARKER_BYTES;
        while i < end {
            let b = qoi[i];
            let len = match b {
                QOI_OP_RGB => {
                    counts[3] += 1;
                    4
                }
                QOI_OP_RGBA => {
                    counts[4] += 1;
                    5
                }
                _ => match b & QOI_TAG_MASK {
                    0 => {
                        counts[0] += 1;
                        1
                    }
                    QOI_OP_DIFF => {
                        counts[1] += 1;
                        1
                    }
                    QOI_OP_LUMA => {
                        counts[2] += 1;
                        2
                    }
                    _ => {
                        counts[5] += 1;
                        1
                    }
                },
            };
            i += len;
        }
        counts
    }

    #[test]
    fn qoi_matches_reference_bytes_across_op_families() {
        let mut corpus: Vec<(u32, u32, Vec<u8>)> = Vec::new();
        for (w, h) in [(0, 4), (4, 0), (1, 1), (1, 2), (1, 3), (1, 4)] {
            corpus.push((w, h, qoi_pattern(w, h, |_, _| [17, 34, 51, 255])));
        }
        for (w, h) in [
            (1, 5),
            (1, 7),
            (2, 3),
            (3, 3),
            (17, 19),
            (31, 7),
            (64, 5),
            (5, 64),
        ] {
            corpus.push((w, h, qoi_pattern(w, h, |_, _| [17, 34, 51, 255])));
            corpus.push((w, h, qoi_pattern(w, h, |_, _| [17, 34, 51, 7])));
            corpus.push((
                w,
                h,
                qoi_pattern(w, h, |x, y| {
                    [100 + (x & 1) as u8, 100 + (y & 1) as u8, 100, 255]
                }),
            ));
            corpus.push((
                w,
                h,
                qoi_pattern(w, h, |x, y| {
                    let v = (x * 3 + y * 5) as u8;
                    [v, v, v, 255]
                }),
            ));
            corpus.push((
                w,
                h,
                qoi_pattern(w, h, |x, y| {
                    [(x * 37) as u8, (y * 53) as u8, (x * y) as u8, 255]
                }),
            ));
            corpus.push((
                w,
                h,
                qoi_pattern(w, h, |x, y| {
                    [
                        (x * 37) as u8,
                        (y * 53) as u8,
                        (x + y) as u8,
                        (x * 7 + y * 11) as u8,
                    ]
                }),
            ));
            corpus.push((
                w,
                h,
                qoi_pattern(w, h, |x, y| match (x + y * 2) % 5 {
                    0 | 2 => [10, 20, 30, 255],
                    1 => [200, 100, 50, 255],
                    3 => [0, 0, 0, 0],
                    _ => [77, 88, 99, 128],
                }),
            ));
            corpus.push((
                w,
                h,
                qoi_pattern(w, h, |x, y| {
                    let phase = (x + y * w) % 211;
                    if phase < 125 {
                        [1, 2, 3, 255]
                    } else if phase < 130 {
                        [1, 2, 4, 255]
                    } else if phase < 190 {
                        [50, 60, 70, 200]
                    } else {
                        [x as u8, y as u8, 9, 255]
                    }
                }),
            ));
        }
        // Run boundary cases at the start, middle, and end of the frame.
        for run_len in [61u32, 62, 63, 123, 124, 125, 186, 187] {
            for (pre, post) in [(0, 9), (7, 9), (7, 0)] {
                let w = pre + run_len + post;
                corpus.push((
                    w,
                    1,
                    qoi_pattern(w, 1, |x, _| {
                        if x < pre {
                            [(x * 13) as u8, 0, 0, 255]
                        } else if x < pre + run_len {
                            [40, 50, 60, 255]
                        } else {
                            [(x * 17) as u8, 200, 10, 255]
                        }
                    }),
                ));
            }
        }
        let mut opcodes = [0usize; 6];
        for (w, h, rgba) in &corpus {
            let expected = reference_qoi_rgba(rgba, *w, *h);
            let actual = encode_qoi_rgba(rgba, *w, *h);
            assert_eq!(actual, expected, "QOI mismatch for {w}x{h}");
            if let Some(qoi) = &actual {
                assert_eq!(
                    crate::paint::scene_replay::decode_qoi_rgba(qoi, *w, *h).as_deref(),
                    Some(rgba.as_slice()),
                    "{w}x{h} must round-trip bit-exactly"
                );
                for (total, count) in opcodes.iter_mut().zip(qoi_opcode_counts(qoi)) {
                    *total += count;
                }
            }
        }
        assert!(
            opcodes.iter().all(|&count| count > 0),
            "missing opcode families: {opcodes:?}"
        );
        let noise = noise_pixels(128 * 128 * 4);
        assert_eq!(
            encode_qoi_rgba(&noise, 128, 128),
            reference_qoi_rgba(&noise, 128, 128)
        );
        assert!(encode_qoi_rgba(&noise, 128, 128).is_none());
    }

    fn assert_qoi_reference_parity(rgba: &[u8], w: u32, h: u32, label: &str) -> Option<Vec<u8>> {
        let expected = reference_qoi_rgba(rgba, w, h);
        let actual = encode_qoi_rgba(rgba, w, h);
        assert_eq!(actual, expected, "{label} QOI mismatch");
        if let Some(qoi) = &actual {
            assert_eq!(
                crate::paint::scene_replay::decode_qoi_rgba(qoi, w, h).as_deref(),
                Some(rgba),
                "{label} must round-trip bit-exactly"
            );
        }
        actual
    }

    #[test]
    fn qoi_simd_run_and_chunk_boundaries_match_reference() {
        // Exact QOI run counts around SIMD strides, 16-pixel chunks, and the 62-pixel cap.
        for run in [0usize, 1, 2, 3, 4, 5, 15, 16, 61, 62, 63, 124, 125] {
            let (pre, post) = (8usize, 8usize);
            let w = pre + 1 + run + post;
            let mut rgba = Vec::with_capacity(w * 4);
            for x in 0..w {
                let px: [u8; 4] = if x < pre {
                    [10, 20, 30, 255]
                } else if x <= pre + run {
                    [40, 50, 60, 128]
                } else {
                    [70, 80, 90, 255]
                };
                rgba.extend_from_slice(&px);
            }
            let qoi = assert_qoi_reference_parity(&rgba, w as u32, 1, &format!("run {run}"));
            assert!(qoi.is_some(), "run {run} should encode");
        }
        // Adjacent distinct pixels cover the no-run path without run chunks.
        let distinct: Vec<u8> = (0..128u32)
            .flat_map(|x| [100 + (x & 1) as u8, 100, 100, 255])
            .collect();
        let qoi = assert_qoi_reference_parity(&distinct, 128, 1, "distinct");
        assert!(qoi.is_some(), "distinct should encode");
        // Long runs crossing run-chunk and staging-buffer flush boundaries, with alpha changes.
        let runs_and_alpha = qoi_pattern(256, 64, |x, y| {
            let alpha = if (x + y) % 37 == 0 { 128 } else { 255 };
            let v = ((x / 8) * 3) as u8;
            [v, 40u8.wrapping_add((y / 4) as u8), 70, alpha]
        });
        let qoi = assert_qoi_reference_parity(&runs_and_alpha, 256, 64, "runs_and_alpha")
            .expect("runs_and_alpha should encode");
        assert!(
            qoi.len() > 1024,
            "expected staging flushes, got {}",
            qoi.len()
        );
        // Mixed op families with alpha transitions across staging-buffer boundaries.
        let mixed = qoi_pattern(128, 64, |x, y| {
            let (bx, by) = (x / 4, y / 4);
            match (bx * 3 + by * 5) % 11 {
                0 => [10, 20, 30, 255],
                1 => [10, 20, 30, 128],
                2 => [11, 21, 31, 255],
                3 => [50, 60, 70, 255],
                4 => [10, 20, 30, 255],
                5 => [200, 100, 50, 255],
                6 => [0, 0, 0, 0],
                _ => [((bx * 7) % 251) as u8, ((by * 11) % 251) as u8, 9, 255],
            }
        });
        let qoi =
            assert_qoi_reference_parity(&mixed, 128, 64, "mixed").expect("mixed should encode");
        assert!(qoi.len() > 512, "expected mixed flush, got {}", qoi.len());
        // A long uniform span surrounded by short runs crosses run chunks and flushes.
        let mut span = Vec::with_capacity(1800 * 4);
        for x in 0..400u32 {
            span.extend_from_slice(&[(x / 2) as u8, (x / 4) as u8, 9, 255]);
        }
        span.extend_from_slice(&[40, 50, 60, 255].repeat(1000));
        for x in 0..400u32 {
            span.extend_from_slice(&[(x / 2 + 80) as u8, (x / 4 + 40) as u8, 9, 255]);
        }
        let qoi = assert_qoi_reference_parity(&span, 1800, 1, "long span")
            .expect("long span should encode");
        assert!(qoi.len() > 512, "expected span flush, got {}", qoi.len());
    }

    #[test]
    fn qoi_encoder_appends_and_preserves_out_on_reject() {
        let pixels = qoi_pattern(64, 64, |x, y| [(x / 2) as u8, (y / 2) as u8, 7, 255]);
        let expected = encode_qoi_rgba(&pixels, 64, 64).unwrap();
        let mut out = vec![9u8, 8, 7];
        assert!(encode_qoi_rgba_into(&pixels, 64, 64, &mut out));
        assert_eq!(&out[..3], &[9, 8, 7]);
        assert_eq!(&out[3..], expected.as_slice());
        let noise = noise_pixels(128 * 128 * 4);
        let mut rejected = vec![9u8, 8, 7];
        assert!(!encode_qoi_rgba_into(&noise, 128, 128, &mut rejected));
        assert_eq!(rejected.as_slice(), &[9, 8, 7]);
        let tiny = qoi_pattern(1, 1, |_, _| [1, 2, 3, 4]);
        let mut small = vec![9u8, 8, 7];
        assert!(!encode_qoi_rgba_into(&tiny, 1, 1, &mut small));
        assert_eq!(small.as_slice(), &[9, 8, 7]);
        let mut wrong = vec![9u8, 8, 7];
        assert!(!encode_qoi_rgba_into(&tiny, 2, 1, &mut wrong));
        assert_eq!(wrong.as_slice(), &[9, 8, 7]);
    }

    #[test]
    fn qoi_round_trips_every_op_family() {
        assert_qoi_round_trip(&qoi_pattern(64, 64, |_, _| [17, 34, 51, 255]), 64, 64);
        // +8 steps stay inside LUMA; 248 -> 0 wraps back to the same delta.
        assert_qoi_round_trip(
            &qoi_pattern(64, 64, |x, _| {
                let v = (x * 8) as u8;
                [v, v, v, 255]
            }),
            64,
            64,
        );
        // 255 -> 0 is a +1 DIFF delta once the subtraction wraps.
        assert_qoi_round_trip(
            &qoi_pattern(64, 64, |x, _| [(x & 1) as u8 * 255, 0, 0, 255]),
            64,
            64,
        );
        assert_qoi_round_trip(
            &qoi_pattern(128, 8, |x, y| [x as u8, y as u8, 0, 255]),
            128,
            8,
        );
        // Alpha transitions and long runs of one pixel.
        assert_qoi_round_trip(
            &qoi_pattern(64, 64, |x, y| {
                [x as u8, y as u8, 3, if y < 2 { 128 } else { 255 }]
            }),
            64,
            64,
        );
        assert_qoi_round_trip(&qoi_pattern(500, 1, |_, _| [1, 2, 3, 4]), 500, 1);
    }

    #[test]
    fn qoi_rejects_incompressible_noise() {
        let noise = noise_pixels(128 * 128 * 4);
        assert!(encode_qoi_rgba(&noise, 128, 128).is_none());
    }

    #[test]
    fn qoi_duplicate_pairs_and_long_runs_match_reference() {
        for run in [1usize, 2, 3, 4, 5, 61, 62, 63, 64, 124, 125, 126, 4000] {
            for (pre, post) in [(0usize, 0usize), (1, 1), (7, 9)] {
                let w = pre + run + post;
                let rgba = qoi_pattern(w as u32, 1, |x, _| {
                    let x = x as usize;
                    if x < pre {
                        [10 + x as u8, 20, 30, 255]
                    } else if x < pre + run {
                        [40, 50, 60, 255]
                    } else {
                        [70 + (x - pre - run) as u8, 80, 90, 255]
                    }
                });
                assert_qoi_reference_parity(&rgba, w as u32, 1, &format!("run {run} pre {pre}"));
            }
        }
    }

    #[test]
    fn qoi_chunk_boundaries_with_pairs_and_runs_match_reference() {
        for prefix in 0..=320usize {
            let mut pixels = Vec::with_capacity((prefix + 140) * 4);
            for i in 0..prefix {
                let v = (i * 3) as u8;
                let a = if i % 11 == 0 { 128 } else { 255 };
                pixels.extend_from_slice(&[v, v.wrapping_add(7), (i * 5) as u8, a]);
            }
            if prefix % 3 == 0 {
                pixels.extend_from_slice(&[200, 100, 50, 255]);
            }
            pixels.extend_from_slice(&[90, 80, 70, 255]);
            pixels.extend_from_slice(&[90, 80, 70, 255]);
            pixels.extend_from_slice(&[33, 44, 55, 128].repeat(130));
            pixels.extend_from_slice(&[10, 20, 30, 77]);
            let w = (pixels.len() / 4) as u32;
            let qoi = assert_qoi_reference_parity(&pixels, w, 1, &format!("chunk prefix {prefix}"))
                .expect("boundary pattern should encode");
            if prefix >= 200 {
                assert!(qoi.len() > 512, "expected long output");
            }
        }
    }

    #[test]
    fn qoi_reject_truncates_flushed_runs_from_prefixed_out() {
        let mut mixed = noise_pixels(64 * 64 * 4);
        mixed[..8].copy_from_slice(&[50, 60, 70, 255, 50, 60, 70, 255]);
        mixed[8..8 + 400 * 4].fill(0);
        let mut out = vec![9u8, 8, 7];
        assert!(!encode_qoi_rgba_into(&mixed, 64, 64, &mut out));
        assert_eq!(out, vec![9u8, 8, 7]);
        assert!(reference_qoi_rgba(&mixed, 64, 64).is_none());
    }

    #[test]
    fn qoi_limit_boundary_accepts_exact_and_rejects_one_over() {
        // 8 DIFF pixels (1 B) and 1 RGBA pixel (5 B): 14 + 13 = 27 == limit (9 * 3).
        let mut exact = Vec::with_capacity(9 * 4);
        for r in 1..=8u8 {
            exact.extend_from_slice(&[r, 0, 0, 255]);
        }
        exact.extend_from_slice(&[8, 0, 0, 128]);
        let expected = reference_qoi_rgba(&exact, 9, 1).expect("exact limit is accepted");
        assert_eq!(expected.len(), 27 + QOI_END_MARKER_BYTES);
        let mut out = vec![9u8, 8, 7];
        assert!(encode_qoi_rgba_into(&exact, 9, 1, &mut out));
        assert_eq!(&out[..3], &[9, 8, 7]);
        assert_eq!(&out[3..], expected.as_slice());

        // 7 DIFF (1 B), 1 LUMA (2 B), and 1 RGBA (5 B): 14 + 14 = 28 == limit + 1.
        let mut over = Vec::with_capacity(9 * 4);
        for r in 1..=7u8 {
            over.extend_from_slice(&[r, 0, 0, 255]);
        }
        over.extend_from_slice(&[8, 8, 0, 255]);
        over.extend_from_slice(&[8, 8, 0, 128]);
        assert!(reference_qoi_rgba(&over, 9, 1).is_none());
        let mut rejected = vec![9u8, 8, 7];
        assert!(!encode_qoi_rgba_into(&over, 9, 1, &mut rejected));
        assert_eq!(rejected.as_slice(), &[9, 8, 7]);
    }

    #[test]
    fn qoi_long_run_past_limit_rejects_without_touching_out() {
        // 11918 RGB pixels (4 B) plus the first run pixel leave limit - written == 64;
        // the remaining 3999 run pixels need 65 run bytes, so the run exceeds by one.
        let prefix_len = 11918usize;
        let run_len = 4000usize;
        let mut pixels = Vec::with_capacity((prefix_len + run_len) * 4);
        for i in 1..=prefix_len {
            pixels.extend_from_slice(&[
                i as u8,
                (i >> 8) as u8,
                if i & 1 == 0 { 0 } else { 128 },
                255,
            ]);
        }
        pixels.extend_from_slice(&[40, 50, 60, 255].repeat(run_len));
        let w = (prefix_len + run_len) as u32;
        assert!(reference_qoi_rgba(&pixels, w, 1).is_none());
        let mut out = vec![9u8, 8, 7];
        assert!(!encode_qoi_rgba_into(&pixels, w, 1, &mut out));
        assert_eq!(out.as_slice(), &[9, 8, 7]);
    }

    #[test]
    fn qoi_decode_rejects_truncated_and_corrupt_streams() {
        let rgba = qoi_pattern(32, 32, |x, y| [x as u8, y as u8, 4, 255]);
        let qoi = encode_qoi_rgba(&rgba, 32, 32).unwrap();
        let decode = crate::paint::scene_replay::decode_qoi_rgba;
        assert_eq!(decode(&qoi, 32, 32).unwrap(), rgba);
        for cut in [0, 4, 13, 21, qoi.len() / 2, qoi.len() - 1] {
            assert!(decode(&qoi[..cut], 32, 32).is_none(), "truncated at {cut}");
        }
        assert!(
            decode(&qoi, 31, 32).is_none(),
            "width must match the header"
        );
        assert!(
            decode(&qoi, 32, 33).is_none(),
            "height must match the header"
        );
        let mut bad_magic = qoi.clone();
        bad_magic[0] = b'x';
        assert!(decode(&bad_magic, 32, 32).is_none());
        let mut bad_marker = qoi.clone();
        let last = bad_marker.len() - 1;
        bad_marker[last] = 0;
        assert!(decode(&bad_marker, 32, 32).is_none());
        let mut bad_channels = qoi.clone();
        bad_channels[12] = 2;
        assert!(decode(&bad_channels, 32, 32).is_none());
        // A body that runs out before the header's pixel count is filled.
        let mut short = qoi[..14].to_vec();
        short.push(0);
        short.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        assert!(decode(&short, 32, 32).is_none());
        // RGBA chunks are invalid in a three-channel stream.
        let mut rgb_stream = qoi[..14].to_vec();
        rgb_stream[12] = 3;
        rgb_stream.extend_from_slice(&[0xff, 1, 2, 3, 4]);
        rgb_stream.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        assert!(decode(&rgb_stream, 32, 32).is_none());
        // A three-channel stream expands alpha to opaque.
        let mut opaque = qoi[..14].to_vec();
        opaque[12] = 3;
        opaque[4..8].copy_from_slice(&2u32.to_be_bytes());
        opaque[8..12].copy_from_slice(&1u32.to_be_bytes());
        opaque.extend_from_slice(&[0xfe, 1, 2, 3, 0xc0]);
        opaque.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(decode(&opaque, 2, 1).unwrap(), [1, 2, 3, 255, 1, 2, 3, 255]);
    }

    fn record_inline_image(pixels: Vec<u8>, w: u32, h: u32) -> Vec<u8> {
        let mut scene = RecordingScene::for_replay();
        scene.raw_images = true;
        scene.set_viewport(64, 64, 0, 0);
        let image = peniko::ImageData {
            data: Blob::from(pixels),
            format: peniko::ImageFormat::Rgba8,
            alpha_type: peniko::ImageAlphaType::Alpha,
            width: w,
            height: h,
        };
        let brush = peniko::ImageBrush::new(image);
        scene.fill(
            PenikoFill::NonZero,
            Affine::IDENTITY,
            brush.as_ref(),
            None,
            &Rect::new(0.0, 0.0, 64.0, 64.0),
            AntiAliasing::Enabled,
        );
        scene.finish_framed()
    }

    fn single_inline_resource(
        bytes: &[u8],
    ) -> (u8, usize, crate::paint::scene_decode::DecodedResources) {
        let header = crate::paint::scene_decode::parse_header(bytes).unwrap();
        let resources = crate::paint::scene_decode::parse_resources(bytes, &header).unwrap();
        assert_eq!(resources.by_hash.len(), 1);
        let (format, len) = resources
            .by_hash
            .values()
            .map(|res| (res.format, res.data.len()))
            .next()
            .unwrap();
        (format, len, resources)
    }

    #[test]
    fn inline_qoi_images_survive_the_scene_wire() {
        let (w, h) = (128u32, 128u32);
        let pixels = qoi_pattern(w, h, |x, y| [(x / 2) as u8, (y / 2) as u8, 7, 255]);
        let qoi = encode_qoi_rgba(&pixels, w, h).unwrap();
        let bytes = record_inline_image(pixels.clone(), w, h);
        let (format, len, mut resources) = single_inline_resource(&bytes);
        assert_eq!(format, IMAGE_FORMAT_QOI);
        assert_eq!(len, qoi.len());
        assert!(len < pixels.len() / 2, "inline frame must shrink");
        let decoded = crate::paint::scene_replay::decode_inline_images(&mut resources);
        let img = decoded.values().next().expect("inline QOI decodes");
        assert_eq!((img.width, img.height), (w, h));
        assert_eq!(img.data.data(), pixels.as_slice());
    }

    #[test]
    fn inline_noise_stays_raw_when_qoi_cannot_shrink_it() {
        let (w, h) = (128u32, 128u32);
        let pixels = noise_pixels(128 * 128 * 4);
        let bytes = record_inline_image(pixels.clone(), w, h);
        let (format, len, _) = single_inline_resource(&bytes);
        assert_eq!(format, 0, "noise keeps the raw transport");
        assert_eq!(len, pixels.len());
    }
}
