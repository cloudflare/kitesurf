// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct KSC0 v19 binary scene sink matching `packages/core/src/paint/scene_decode.rs`.

use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;
use kurbo::{BezPath, PathEl};

/// Maximum gradient stops retained per gradient.
const MAX_GRADIENT_STOPS: usize = 256;
use crate::{
    BlendModeKind, BoxShadowParams, ClipShape, FilterOp, GradientStop, PaintGlyph, PaintGlyphRun,
    PaintPartKind, PaintSink, Rgba8,
};

pub const WIRE_VERSION: u32 = 19;
pub const HEADER_SIZE: usize = 40;

const HEADER_MAGIC: [u8; 4] = *b"KSC0";
const LAYER_CLIP_BOUND: f32 = 1.0e5;
const FORM_CONTROL_FONT_ID: u32 = 0;
const ZERO_GRADIENT_STOP: GradientStop = GradientStop {
    offset: 0.0,
    color: Rgba8::TRANSPARENT,
};

const TAG_PUSH_LAYER: u8 = 0x01;
const TAG_PUSH_CLIP_LAYER: u8 = 0x02;
const TAG_POP_LAYER: u8 = 0x03;
const TAG_FILL: u8 = 0x04;
const TAG_STROKE: u8 = 0x05;
const TAG_GLYPH_RUN: u8 = 0x06;
const TAG_BOX_SHADOW: u8 = 0x07;
const TAG_TEXT_RUN: u8 = 0x08;
const TAG_PART: u8 = 0x09;
const TAG_RECT_CLIP: u8 = 0x0d;
const TAG_LAYER_FILTER: u8 = 0x0e;
const TAG_BACKDROP_FILTER: u8 = 0x0f;
const TAG_GLYPH_RUN_COMPACT: u8 = 0x10;
const TAG_SCENE_META: u8 = 0x11;

const SCENE_FLAG_NON_SOURCE_OVER: u32 = 1 << 0;
const SCENE_FLAG_HAS_FILTER: u32 = 1 << 1;
const SCENE_FLAG_OPAQUE_BG: u32 = 1 << 2;
const SCENE_FLAG_UNBALANCED: u32 = 1 << 3;

const PAINT_SOLID: u8 = 0x00;
const PAINT_GRADIENT: u8 = 0x01;
const PAINT_IMAGE: u8 = 0x02;
const PAINT_SAME_AS_PREV: u8 = 0x04;

const PATH_MOVE: u8 = 0x00;
const PATH_LINE: u8 = 0x01;
const PATH_QUAD: u8 = 0x02;
const PATH_CURVE: u8 = 0x03;
const PATH_CLOSE: u8 = 0x04;
const PATH_END: u8 = 0xff;

const PATH_PREC_F32: u8 = 0x01;
const PATH_PREC_RECT_Q3: u8 = 0x02;
const PATH_PREC_RECT_F32: u8 = 0x03;

const TXFORM_IDENTITY: u8 = 0x00;
const TXFORM_SAME_AS_PREV: u8 = 0x01;
const TXFORM_FULL: u8 = 0x02;
const TXFORM_TRANSLATE_Q3: u8 = 0x03;
const TXFORM_TRANSLATE_F32: u8 = 0x04;

const FILTER_GAUSSIAN_BLUR: u8 = 0x00;
const FILTER_COLOR_MATRIX: u8 = 0x01;
const FILTER_DROP_SHADOW: u8 = 0x02;

pub const RES_KIND_IMAGE: u8 = 0;
pub const RES_KIND_FONT_METADATA: u8 = 2;
pub const IMAGE_FORMAT_ENCODED: u8 = 2;
const FONT_METADATA_BYTES: usize = 20;
const RESOURCE_ENTRY_RESERVED_BYTES: usize = 2;

const Q3_SCALE: f32 = 8.0;
const Q3_PIXELS_PER_UNIT: f32 = 0.125;
const Q3_MAX_ABS: f32 = 4095.875;
const IDENTITY_MATRIX: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

struct ResourceEntry {
    hash: u64,
    width: u32,
    height: u32,
    kind: u8,
    format: u8,
    data: Vec<u8>,
}

struct FormControlFont {
    font_id: u32,
    bytes: Vec<u8>,
    face_index: u32,
}

/// Binary KSC0 v19 scene encoder implementing [`PaintSink`] directly.
pub struct Ksc0Sink {
    buf: Vec<u8>,
    viewport_w: u32,
    viewport_h: u32,
    scroll_x: u32,
    scroll_y: u32,
    render_top_y: u32,
    render_h: u32,
    op_count: u32,
    scene_flags: u32,
    scene_meta_offset: usize,
    resource_offset: u32,
    resources: Vec<ResourceEntry>,
    resources_appended: bool,
    used_images: rustc_hash::FxHashSet<u64>,
    image_dims: rustc_hash::FxHashMap<u64, (u32, u32)>,
    used_fonts: rustc_hash::FxHashSet<u32>,
    layer_depth: i32,
    emit_parts: bool,
    transform_stack: Vec<[f64; 6]>,
    path_scratch: BezPath,
    part_markers: Vec<bool>,
    last_emitted_transform: Option<[f32; 6]>,
    last_solid_paint: Option<Rgba8>,
    form_control_font: Option<FormControlFont>,
    shaper: wave_text::shape::Shaper,
    shaped: wave_text::shape::ShapedBuffer,
    form_glyphs: Vec<PaintGlyph>,
    canvas_drawer: Option<fn(NodeId, PhysicalRect, &mut dyn PaintSink) -> bool>,
}

impl Ksc0Sink {
    /// Allocate a KSC0 v19 sink ready to record ops for the given viewport.
    pub fn new(viewport_w: u32, viewport_h: u32, emit_parts: bool) -> Self {
        let mut sink = Self {
            buf: Vec::with_capacity(4096),
            viewport_w,
            viewport_h,
            scroll_x: 0,
            scroll_y: 0,
            render_top_y: 0,
            render_h: viewport_h,
            op_count: 0,
            scene_flags: 0,
            scene_meta_offset: 0,
            resource_offset: 0,
            resources: Vec::new(),
            resources_appended: false,
            used_images: rustc_hash::FxHashSet::default(),
            image_dims: rustc_hash::FxHashMap::default(),
            used_fonts: rustc_hash::FxHashSet::default(),
            layer_depth: 0,
            emit_parts,
            transform_stack: Vec::with_capacity(8),
            path_scratch: BezPath::new(),
            part_markers: Vec::with_capacity(8),
            last_emitted_transform: None,
            last_solid_paint: None,
            form_control_font: None,
            shaper: wave_text::shape::Shaper::new(),
            shaped: wave_text::shape::ShapedBuffer::default(),
            form_glyphs: Vec::new(),
            canvas_drawer: None,
        };
        sink.init_buffer();
        sink
    }

    /// Record viewport scroll offsets written into the KSC0 header.
    pub fn set_scroll(&mut self, scroll_x: u32, scroll_y: u32) {
        self.scroll_x = scroll_x;
        self.scroll_y = scroll_y;
    }

    /// Record the render band top y and height written into the KSC0 header.
    pub fn set_render_region(&mut self, top_y: u32, height: u32) {
        self.render_top_y = top_y;
        self.render_h = height;
    }

    fn record_opaque_background(&mut self, rect: PhysicalRect, color: Rgba8) {
        if color.0[3] != 255
            || self.layer_depth != 0
            || self.viewport_w == 0
            || self.viewport_h == 0
            || self.current_transform() != IDENTITY_MATRIX
        {
            return;
        }
        let render_h = if self.render_h > 0 {
            self.render_h
        } else {
            self.viewport_h
        };
        let viewport_w = self.viewport_w as f32;
        let render_h = render_h as f32;
        let covers = rect.x <= 0.0
            && rect.y <= 0.0
            && rect.x + rect.width >= viewport_w
            && rect.y + rect.height >= render_h;
        if covers {
            self.scene_flags |= SCENE_FLAG_OPAQUE_BG;
        }
    }

    /// Register an image resource written into the KSC0 resource table.
    pub fn register_image_resource(
        &mut self,
        hash: u64,
        width: u32,
        height: u32,
        format: u8,
        data: &[u8],
    ) {
        self.resources
            .retain(|entry| !(entry.kind == RES_KIND_IMAGE && entry.hash == hash));
        self.resources.push(ResourceEntry {
            hash,
            width,
            height,
            kind: RES_KIND_IMAGE,
            format,
            data: data.to_vec(),
        });
    }

    /// Register font metadata written into the KSC0 resource table.
    pub fn register_font_resource(
        &mut self,
        font_id: u32,
        stable_hash: u64,
        blob_hash: u64,
        face_index: u32,
        upem: u32,
    ) {
        let hash = u64::from(font_id);
        self.resources
            .retain(|entry| !(entry.kind == RES_KIND_FONT_METADATA && entry.hash == hash));
        let mut payload = [0u8; FONT_METADATA_BYTES];
        payload[0..8].copy_from_slice(&stable_hash.to_le_bytes());
        payload[8..16].copy_from_slice(&blob_hash.to_le_bytes());
        payload[16..20].copy_from_slice(&face_index.to_le_bytes());
        self.resources.push(ResourceEntry {
            hash,
            width: 0,
            height: upem,
            kind: RES_KIND_FONT_METADATA,
            format: 0,
            data: payload.to_vec(),
        });
    }

    /// Image hashes referenced by recorded ops, sorted ascending.
    pub fn used_image_hashes(&self) -> Vec<u64> {
        let mut hashes: Vec<u64> = self.used_images.iter().copied().collect();
        hashes.sort_unstable();
        hashes
    }

    /// Font ids referenced by recorded glyph runs, sorted ascending.
    pub fn used_font_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.used_fonts.iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Record intrinsic pixel dimensions so `draw_image_ref` maps rect -> image space.
    pub fn set_image_dimensions(&mut self, image_hash: u64, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.image_dims.insert(image_hash, (width, height));
        }
    }

    /// Install a callback that replays vector Canvas 2D ops for `<canvas>` elements.
    pub fn set_canvas_drawer(
        &mut self,
        drawer: fn(NodeId, PhysicalRect, &mut dyn PaintSink) -> bool,
    ) {
        self.canvas_drawer = Some(drawer);
    }

    /// Sorted image hashes referenced by recorded ops, clearing the set.
    pub fn take_used_images(&mut self) -> Vec<u64> {
        let hashes = self.used_image_hashes();
        self.used_images.clear();
        hashes
    }

    /// Sorted font ids referenced by recorded glyph runs, clearing the set.
    pub fn take_used_fonts(&mut self) -> Vec<u32> {
        let ids = self.used_font_ids();
        self.used_fonts.clear();
        ids
    }

    /// Reset state for a new frame while retaining the underlying buffer capacity.
    pub fn reset(&mut self, viewport_w: u32, viewport_h: u32, emit_parts: bool) {
        self.buf.clear();
        self.viewport_w = viewport_w;
        self.viewport_h = viewport_h;
        self.scroll_x = 0;
        self.scroll_y = 0;
        self.render_top_y = 0;
        self.render_h = viewport_h;
        self.op_count = 0;
        self.scene_flags = 0;
        self.resource_offset = 0;
        self.resources.clear();
        self.resources_appended = false;
        self.used_images.clear();
        self.image_dims.clear();
        self.used_fonts.clear();
        self.layer_depth = 0;
        self.emit_parts = emit_parts;
        self.transform_stack.clear();
        self.path_scratch.truncate(0);
        self.part_markers.clear();
        self.last_emitted_transform = None;
        self.last_solid_paint = None;
        self.form_control_font = None;
        self.shaped.clear();
        self.form_glyphs.clear();
        self.canvas_drawer = None;
        self.init_buffer();
    }

    /// Configure the font used to shape rasterizable form-control text.
    pub fn set_form_control_font(&mut self, font_id: u32, bytes: Vec<u8>, face_index: u32) {
        if bytes.is_empty() {
            self.form_control_font = None;
            return;
        }
        let blob_hash = fx_hash_u64(&bytes);
        self.resources.retain(|entry| {
            !(entry.kind == RES_KIND_FONT_METADATA && entry.hash == u64::from(font_id))
        });
        self.register_font_resource(font_id, blob_hash, blob_hash, face_index, 1000);
        self.form_control_font = Some(FormControlFont {
            font_id,
            bytes,
            face_index,
        });
    }

    /// Patch the 40-byte header and leading `TAG_SCENE_META` word, returning encoded bytes.
    pub fn finish(&mut self) -> &[u8] {
        if self.layer_depth != 0 {
            self.scene_flags |= SCENE_FLAG_UNBALANCED;
        }
        if !self.resources.is_empty() && !self.resources_appended {
            self.resource_offset = self.buf.len() as u32;
            self.append_resources();
            self.resources_appended = true;
        }
        self.patch_u32(4, WIRE_VERSION);
        self.patch_u32(8, self.viewport_w);
        self.patch_u32(12, self.viewport_h);
        self.patch_u32(16, self.scroll_x);
        self.patch_u32(20, self.scroll_y);
        self.patch_u32(24, self.op_count);
        self.patch_u32(28, self.resource_offset);
        self.patch_u32(32, self.render_top_y);
        self.patch_u32(36, self.render_h);
        self.patch_u32(self.scene_meta_offset + 1, self.scene_flags);
        &self.buf
    }

    fn append_resources(&mut self) {
        let count = self.resources.len() as u32;
        self.push_u32(count);
        let mut entries: Vec<usize> = (0..self.resources.len()).collect();
        entries.sort_unstable_by_key(|&index| self.resources[index].hash);
        for index in entries {
            let entry = &self.resources[index];
            self.buf.extend_from_slice(&entry.hash.to_le_bytes());
            self.buf.extend_from_slice(&entry.width.to_le_bytes());
            self.buf.extend_from_slice(&entry.height.to_le_bytes());
            self.buf.push(entry.kind);
            self.buf.push(entry.format);
            self.buf
                .extend_from_slice(&[0u8; RESOURCE_ENTRY_RESERVED_BYTES]);
            self.buf
                .extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
            self.buf.extend_from_slice(&entry.data);
        }
    }

    /// Number of drawing and layer ops recorded (excludes `Part` and `SceneMeta`).
    pub fn op_count(&self) -> u32 {
        self.op_count
    }

    /// Scene flags that will be written into `TAG_SCENE_META`.
    pub fn scene_flags(&self) -> u32 {
        if self.layer_depth != 0 {
            self.scene_flags | SCENE_FLAG_UNBALANCED
        } else {
            self.scene_flags
        }
    }

    fn init_buffer(&mut self) {
        self.buf.extend_from_slice(&HEADER_MAGIC);
        self.buf.resize(HEADER_SIZE, 0);
        self.scene_meta_offset = self.buf.len();
        self.buf.push(TAG_SCENE_META);
        self.push_u32(0);
    }

    fn current_transform(&self) -> [f64; 6] {
        self.transform_stack
            .last()
            .copied()
            .unwrap_or(IDENTITY_MATRIX)
    }

    fn patch_u32(&mut self, offset: usize, value: u32) {
        self.buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn push_u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn push_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn push_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn push_i16(&mut self, value: i16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn push_f32(&mut self, value: f32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn write_transform(&mut self, m: [f64; 6]) {
        let cur = [
            m[0] as f32,
            m[1] as f32,
            m[2] as f32,
            m[3] as f32,
            m[4] as f32,
            m[5] as f32,
        ];
        if cur == [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] {
            self.last_emitted_transform = Some(cur);
            self.buf.push(TXFORM_IDENTITY);
            return;
        }
        if self.last_emitted_transform == Some(cur) {
            self.buf.push(TXFORM_SAME_AS_PREV);
            return;
        }
        self.last_emitted_transform = Some(cur);
        if cur[0] == 1.0 && cur[1] == 0.0 && cur[2] == 0.0 && cur[3] == 1.0 {
            let tx = cur[4];
            let ty = cur[5];
            let qx = tx * Q3_SCALE;
            let qy = ty * Q3_SCALE;
            if fits_q3(tx)
                && fits_q3(ty)
                && (qx as i16) as f32 * Q3_PIXELS_PER_UNIT == tx
                && (qy as i16) as f32 * Q3_PIXELS_PER_UNIT == ty
            {
                self.buf.push(TXFORM_TRANSLATE_Q3);
                self.push_i16(qx as i16);
                self.push_i16(qy as i16);
            } else {
                self.buf.push(TXFORM_TRANSLATE_F32);
                self.push_f32(tx);
                self.push_f32(ty);
            }
            return;
        }
        self.buf.push(TXFORM_FULL);
        for v in cur {
            self.push_f32(v);
        }
    }

    fn write_solid_paint(&mut self, color: Rgba8) {
        if self.last_solid_paint == Some(color) {
            self.buf.push(PAINT_SAME_AS_PREV);
            return;
        }
        self.buf.push(PAINT_SOLID);
        self.buf.extend_from_slice(&color.0);
        self.last_solid_paint = Some(color);
    }

    fn write_rect(&mut self, rect: PhysicalRect) {
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.x + rect.width;
        let y1 = rect.y + rect.height;
        if fits_q3(x0) && fits_q3(y0) && fits_q3(x1) && fits_q3(y1) {
            self.buf.push(PATH_PREC_RECT_Q3);
            self.push_i16(to_q3(x0));
            self.push_i16(to_q3(y0));
            self.push_i16(to_q3(x1));
            self.push_i16(to_q3(y1));
        } else {
            self.buf.push(PATH_PREC_RECT_F32);
            self.push_f32(x0);
            self.push_f32(y0);
            self.push_f32(x1);
            self.push_f32(y1);
        }
    }

    fn begin_fill(&mut self, color: Rgba8) {
        let m = self.current_transform();
        self.buf.push(TAG_FILL);
        self.buf.push(0);
        self.write_transform(m);
        self.buf.push(0);
        self.write_solid_paint(color);
    }

    fn write_rounded_path(&mut self, rect: PhysicalRect, radii: [f32; 4]) {
        crate::borders_shadows::build_contour_path_into(
            rect,
            radii,
            crate::borders_shadows::CornerShape::Round,
            &mut self.path_scratch,
        );
    }

    fn write_clip_shape(&mut self, clip: ClipShape) {
        match clip {
            ClipShape::Rect(rect) => self.write_rect(rect),
            ClipShape::RoundedRect { rect, radii } => {
                self.write_rounded_path(rect, radii);
                write_path(&mut self.buf, &self.path_scratch);
            }
            ClipShape::RoundedRectElliptical { rect, radii } => {
                crate::borders_shadows::build_contour_path_elliptical_into(
                    rect,
                    radii,
                    crate::borders_shadows::CornerShape::Round,
                    &mut self.path_scratch,
                );
                write_path(&mut self.buf, &self.path_scratch);
            }
            ClipShape::Path(path) | ClipShape::EvenOddPath(path) => {
                write_path(&mut self.buf, &path)
            }
        }
    }

    fn write_filter_ops(&mut self, filters: &[FilterOp]) {
        let count = filters.len().min(u8::MAX as usize);
        self.buf.push(count as u8);
        for op in filters.iter().take(count) {
            match *op {
                FilterOp::GaussianBlur(std_dev) => {
                    self.buf.push(FILTER_GAUSSIAN_BLUR);
                    self.push_f32(std_dev);
                    self.buf.push(0);
                }
                FilterOp::ColorMatrix(m) => {
                    self.buf.push(FILTER_COLOR_MATRIX);
                    for v in m {
                        self.push_f32(v);
                    }
                }
                FilterOp::DropShadow {
                    dx,
                    dy,
                    blur,
                    color,
                } => {
                    self.buf.push(FILTER_DROP_SHADOW);
                    self.push_f32(dx);
                    self.push_f32(dy);
                    self.push_f32(blur);
                    for c in color.0 {
                        self.push_f32(f32::from(c) / 255.0);
                    }
                    self.buf.push(0);
                }
            }
        }
    }

    fn write_gradient_stops(&mut self, stops: &[GradientStop]) {
        let count = stops.len().min(MAX_GRADIENT_STOPS);
        self.push_u16(count as u16);
        for stop in stops.iter().take(count) {
            self.push_f32(stop.offset);
            self.buf.push(0);
            for c in stop.color.0 {
                self.push_f32(f32::from(c) / 255.0);
            }
        }
    }

    fn write_brush_transform(&mut self, matrix: Option<[f32; 6]>) {
        match matrix {
            None => self.buf.push(0),
            Some(values) => {
                self.buf.push(1);
                for value in values {
                    self.push_f32(value);
                }
            }
        }
    }

    fn draw_linear_gradient_impl(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
        repeating: bool,
    ) {
        let mut buffer = [ZERO_GRADIENT_STOP; MAX_GRADIENT_STOPS];
        let plan = plan_gradient_stops(stops, &mut buffer);
        let (draw_start, draw_end, stop_len) = match plan {
            GradientPlan::Empty => (start, end, 0),
            GradientPlan::Solid(color) => {
                self.fill_rect(rect, color);
                return;
            }
            GradientPlan::Flat { last, .. } if repeating => {
                self.fill_rect(rect, last);
                return;
            }
            GradientPlan::Flat {
                offset,
                first,
                last,
            } => (
                start,
                end,
                write_flat_stop_pair(&mut buffer, offset, first, last),
            ),
            GradientPlan::Stops { len, first, last } => (
                lerp_point(start, end, first),
                lerp_point(start, end, last),
                len,
            ),
        };
        let m = self.current_transform();
        self.buf.push(TAG_FILL);
        self.buf.push(0);
        self.write_transform(m);
        self.write_brush_transform(None);
        self.buf.push(PAINT_GRADIENT);
        self.buf
            .extend_from_slice(&[0, u8::from(repeating), 0, 0, 0]);
        self.push_f32(draw_start[0]);
        self.push_f32(draw_start[1]);
        self.push_f32(draw_end[0]);
        self.push_f32(draw_end[1]);
        self.write_gradient_stops(&buffer[..stop_len]);
        self.last_solid_paint = None;
        self.write_rect(rect);
        self.op_count = self.op_count.saturating_add(1);
    }

    fn draw_radial_gradient_impl(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
        repeating: bool,
    ) {
        let rx = radii[0].max(0.0);
        let ry = radii[1].max(0.0);
        let elliptical = rx > 0.0 && ry > 0.0 && (rx - ry).abs() > f32::EPSILON;
        let radius = if elliptical { rx } else { rx.max(ry) };
        let mut buffer = [ZERO_GRADIENT_STOP; MAX_GRADIENT_STOPS];
        let plan = plan_gradient_stops(stops, &mut buffer);
        let mut start_radius = 0.0_f32;
        let mut end_radius = radius;
        let stop_len = match plan {
            GradientPlan::Empty => 0,
            GradientPlan::Solid(color) => {
                self.fill_rect(rect, color);
                return;
            }
            GradientPlan::Flat { last, .. } if repeating => {
                self.fill_rect(rect, last);
                return;
            }
            GradientPlan::Flat {
                offset,
                first,
                last,
            } => {
                start_radius = 0.0;
                end_radius = radius;
                write_flat_stop_pair(&mut buffer, offset, first, last)
            }
            GradientPlan::Stops { len, first, last } => {
                if repeating {
                    let span = last - first;
                    if first >= 0.0 {
                        start_radius = first * radius;
                        end_radius = last * radius;
                    } else {
                        let raw_phase = first - (first / span).floor() * span;
                        let phase = if raw_phase >= span {
                            0.0
                        } else {
                            raw_phase.max(0.0)
                        };
                        start_radius = phase * radius;
                        end_radius = (phase + span) * radius;
                    }
                    len
                } else if first < 0.0 {
                    if last <= 0.0 {
                        self.fill_rect(rect, buffer[len - 1].color);
                        return;
                    }
                    let mut raw = [ZERO_GRADIENT_STOP; MAX_GRADIENT_STOPS];
                    let count = sanitize_stops(stops, &mut raw);
                    start_radius = 0.0;
                    end_radius = last * radius;
                    window_gradient_stops(&raw[..count], 0.0, last, &mut buffer)
                } else {
                    start_radius = first * radius;
                    end_radius = last * radius;
                    len
                }
            }
        };
        let brush = elliptical.then(|| {
            let scale_y = ry / rx;
            [1.0, 0.0, 0.0, scale_y, 0.0, center[1] * (1.0 - scale_y)]
        });
        let m = self.current_transform();
        self.buf.push(TAG_FILL);
        self.buf.push(0);
        self.write_transform(m);
        self.write_brush_transform(brush);
        self.buf.push(PAINT_GRADIENT);
        self.buf
            .extend_from_slice(&[1, u8::from(repeating), 0, 0, 0]);
        self.push_f32(center[0]);
        self.push_f32(center[1]);
        self.push_f32(start_radius);
        self.push_f32(center[0]);
        self.push_f32(center[1]);
        self.push_f32(end_radius);
        self.write_gradient_stops(&buffer[..stop_len]);
        self.last_solid_paint = None;
        self.write_rect(rect);
        self.op_count = self.op_count.saturating_add(1);
    }

    fn draw_conic_gradient_impl(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
        repeating: bool,
    ) {
        let base = angle_deg.to_radians() - core::f32::consts::FRAC_PI_2;
        let mut buffer = [ZERO_GRADIENT_STOP; MAX_GRADIENT_STOPS];
        let (start_angle, end_angle, stop_len) = if repeating {
            match plan_gradient_stops(stops, &mut buffer) {
                GradientPlan::Empty => (base, base + core::f32::consts::TAU, 0),
                GradientPlan::Solid(color) | GradientPlan::Flat { last: color, .. } => {
                    self.fill_rect(rect, color);
                    return;
                }
                GradientPlan::Stops { len, first, last } => (
                    base + first * core::f32::consts::TAU,
                    base + last * core::f32::consts::TAU,
                    len,
                ),
            }
        } else {
            let mut raw = [ZERO_GRADIENT_STOP; MAX_GRADIENT_STOPS];
            let count = sanitize_stops(stops, &mut raw);
            if count == 1 {
                self.fill_rect(rect, raw[0].color);
                return;
            }
            let len = if count == 0 {
                0
            } else if raw[0].offset == raw[count - 1].offset {
                let offset = raw[0].offset;
                if offset <= 0.0 {
                    self.fill_rect(rect, raw[count - 1].color);
                    return;
                }
                if offset >= 1.0 {
                    self.fill_rect(rect, raw[0].color);
                    return;
                }
                write_flat_stop_pair(&mut buffer, offset, raw[0].color, raw[count - 1].color)
            } else {
                window_gradient_stops(&raw[..count], 0.0, 1.0, &mut buffer)
            };
            (base, base + core::f32::consts::TAU, len)
        };
        let m = self.current_transform();
        self.buf.push(TAG_FILL);
        self.buf.push(0);
        self.write_transform(m);
        self.write_brush_transform(None);
        self.buf.push(PAINT_GRADIENT);
        // Sweep shaders wrap angles modulo 2pi, so Repeat keeps the top-right quadrant.
        self.buf.extend_from_slice(&[2, 1, 0, 0, 0]);
        self.push_f32(center[0]);
        self.push_f32(center[1]);
        self.push_f32(start_angle);
        self.push_f32(end_angle);
        self.write_gradient_stops(&buffer[..stop_len]);
        self.last_solid_paint = None;
        self.write_rect(rect);
        self.op_count = self.op_count.saturating_add(1);
    }
}

enum GradientPlan {
    Empty,
    Solid(Rgba8),
    Flat {
        offset: f32,
        first: Rgba8,
        last: Rgba8,
    },
    Stops {
        len: usize,
        first: f32,
        last: f32,
    },
}

fn write_flat_stop_pair(
    buffer: &mut [GradientStop; MAX_GRADIENT_STOPS],
    offset: f32,
    first: Rgba8,
    last: Rgba8,
) -> usize {
    buffer[0] = GradientStop {
        offset,
        color: first,
    };
    buffer[1] = GradientStop {
        offset,
        color: last,
    };
    2
}

fn sanitize_stops(stops: &[GradientStop], out: &mut [GradientStop; MAX_GRADIENT_STOPS]) -> usize {
    let count = stops.len().min(MAX_GRADIENT_STOPS);
    let mut prev = f32::NEG_INFINITY;
    for (slot, stop) in out[..count].iter_mut().zip(&stops[..count]) {
        let fallback = if prev.is_finite() { prev } else { 0.0 };
        let raw = if stop.offset.is_finite() {
            stop.offset
        } else {
            fallback
        };
        let offset = if prev.is_finite() { raw.max(prev) } else { raw };
        prev = offset;
        *slot = GradientStop {
            offset,
            color: stop.color,
        };
    }
    count
}

fn plan_gradient_stops(
    stops: &[GradientStop],
    out: &mut [GradientStop; MAX_GRADIENT_STOPS],
) -> GradientPlan {
    let count = sanitize_stops(stops, out);
    if count == 0 {
        return GradientPlan::Empty;
    }
    if count == 1 {
        return GradientPlan::Solid(out[0].color);
    }
    let first = out[0].offset;
    let last = out[count - 1].offset;
    if last <= first {
        if first <= 0.0 {
            return GradientPlan::Solid(out[count - 1].color);
        }
        if first >= 1.0 {
            return GradientPlan::Solid(out[0].color);
        }
        return GradientPlan::Flat {
            offset: first,
            first: out[0].color,
            last: out[count - 1].color,
        };
    }
    let span = last - first;
    for stop in &mut out[..count] {
        stop.offset = ((stop.offset - first) / span).clamp(0.0, 1.0);
    }
    GradientPlan::Stops {
        len: count,
        first,
        last,
    }
}

fn lerp_point(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn lerp_rgba8(a: Rgba8, b: Rgba8, t: f32) -> Rgba8 {
    let channel = |index: usize| {
        let av = f32::from(a.0[index]);
        let bv = f32::from(b.0[index]);
        (av + (bv - av) * t).round().clamp(0.0, 255.0) as u8
    };
    Rgba8([channel(0), channel(1), channel(2), channel(3)])
}

fn sample_gradient_color(stops: &[GradientStop], t: f32) -> Rgba8 {
    if stops.is_empty() {
        return Rgba8::TRANSPARENT;
    }
    if t <= stops[0].offset {
        return stops[0].color;
    }
    let last = stops[stops.len() - 1];
    if t >= last.offset {
        return last.color;
    }
    for pair in stops.windows(2) {
        let left = pair[0];
        let right = pair[1];
        if t <= right.offset {
            if t <= left.offset {
                return left.color;
            }
            let span = right.offset - left.offset;
            if span <= 0.0 {
                return right.color;
            }
            let fraction = ((t - left.offset) / span).clamp(0.0, 1.0);
            return lerp_rgba8(left.color, right.color, fraction);
        }
    }
    last.color
}

fn window_gradient_stops(
    raw: &[GradientStop],
    win_start: f32,
    win_end: f32,
    out: &mut [GradientStop; MAX_GRADIENT_STOPS],
) -> usize {
    if raw.is_empty() {
        return 0;
    }
    let span = win_end - win_start;
    if !span.is_finite() || span <= 0.0 {
        return 0;
    }
    let end_coincident = raw.iter().filter(|stop| stop.offset == win_end).count();
    let end_slots = if end_coincident > 0 {
        end_coincident
    } else {
        1
    }
    .clamp(1, MAX_GRADIENT_STOPS - 1);
    let max_prefix = MAX_GRADIENT_STOPS - end_slots;
    let mut len = 0usize;
    let start_coincident = raw.iter().any(|stop| stop.offset == win_start);
    if start_coincident {
        for stop in raw.iter().filter(|stop| stop.offset == win_start) {
            if len >= max_prefix {
                break;
            }
            out[len] = GradientStop {
                offset: 0.0,
                color: stop.color,
            };
            len += 1;
        }
    }
    if len == 0 {
        out[0] = GradientStop {
            offset: 0.0,
            color: sample_gradient_color(raw, win_start),
        };
        len = 1;
    }
    for stop in raw {
        if stop.offset <= win_start || stop.offset >= win_end {
            continue;
        }
        if len >= max_prefix {
            break;
        }
        out[len] = GradientStop {
            offset: ((stop.offset - win_start) / span).clamp(0.0, 1.0),
            color: stop.color,
        };
        len += 1;
    }
    if end_coincident > 0 {
        for stop in raw.iter().filter(|stop| stop.offset == win_end) {
            if len >= MAX_GRADIENT_STOPS {
                break;
            }
            out[len] = GradientStop {
                offset: 1.0,
                color: stop.color,
            };
            len += 1;
        }
    }
    if len < MAX_GRADIENT_STOPS && out[len - 1].offset < 1.0 && end_coincident == 0 {
        out[len] = GradientStop {
            offset: 1.0,
            color: sample_gradient_color(raw, win_end),
        };
        len += 1;
    }
    len
}

impl Ksc0Sink {
    #[allow(clippy::too_many_arguments)]
    fn draw_form_control_glyphs(
        &mut self,
        text: &str,
        x: f32,
        baseline_y: f32,
        height: f32,
        color: Rgba8,
    ) -> bool {
        let Some(font) = self.form_control_font.as_ref() else {
            return false;
        };
        let font_size_px = height.clamp(1.0, 256.0);
        self.shaped.clear();
        let params = wave_text::shape::ShapeRunParams {
            font_id: font.font_id,
            font_generation: 1,
            font_bytes: &font.bytes,
            font_blob: None,
            face_index: font.face_index,
            font_size_px,
            text,
            source_offset: 0,
            is_rtl: false,
            is_vertical: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            options: wave_text::shape::ShapeRunOptions::default(),
        };
        self.shaper.shape_run(params, &mut self.shaped);
        let run_count = self.shaped.runs.len();
        let mut glyph_buf = std::mem::take(&mut self.form_glyphs);
        let mut pen_x = x;
        let mut shaped_any = false;
        for run_index in 0..run_count {
            let Some(run) = self.shaped.runs.get(run_index).copied() else {
                continue;
            };
            glyph_buf.clear();
            let start = run.glyph_start as usize;
            let end = start.saturating_add(run.glyph_len as usize);
            let glyphs = self.shaped.glyphs.get(start..end).unwrap_or(&[]);
            for (index, glyph) in glyphs.iter().enumerate() {
                let next_cluster = glyphs
                    .get(index + 1)
                    .map(|next| next.cluster)
                    .unwrap_or(text.len() as u32);
                glyph_buf.push(PaintGlyph {
                    glyph_id: glyph.glyph_id,
                    x: pen_x + glyph.x_offset,
                    y: baseline_y + glyph.y_offset,
                    source_start: glyph.cluster,
                    source_end: next_cluster.max(glyph.cluster),
                });
                pen_x += if run.is_vertical {
                    glyph.y_advance
                } else {
                    glyph.x_advance
                };
            }
            if !glyph_buf.is_empty() {
                shaped_any = true;
                self.draw_glyph_run(PaintGlyphRun {
                    font_id: run.font_id,
                    font_size_px: run.font_size_px,
                    color,
                    baseline_y,
                    is_vertical: run.is_vertical,
                    glyphs: &glyph_buf,
                });
            }
        }
        self.form_glyphs = glyph_buf;
        shaped_any
    }
}

impl PaintSink for Ksc0Sink {
    fn push_transform(&mut self, matrix: [f64; 6]) {
        let next = multiply_affine(self.current_transform(), matrix);
        self.transform_stack.push(next);
    }

    fn pop_transform(&mut self) {
        self.transform_stack.pop();
    }

    fn push_clip(&mut self, clip: ClipShape) {
        if matches!(clip, ClipShape::Rect(_)) {
            self.buf.push(TAG_RECT_CLIP);
        }
        let m = self.current_transform();
        self.buf.push(TAG_PUSH_CLIP_LAYER);
        self.write_transform(m);
        self.write_clip_shape(clip);
        self.op_count = self.op_count.saturating_add(1);
        self.layer_depth += 1;
    }

    fn pop_clip(&mut self) {
        self.buf.push(TAG_POP_LAYER);
        self.op_count = self.op_count.saturating_add(1);
        self.layer_depth -= 1;
    }

    fn push_opacity(&mut self, alpha: f32) {
        self.push_layer(BlendModeKind::Normal, alpha, None);
    }

    fn pop_opacity(&mut self) {
        self.pop_layer();
    }

    fn push_isolation_layer(&mut self) {
        self.push_layer(BlendModeKind::Normal, 1.0 - f32::EPSILON, None);
    }

    fn push_layer_filter(&mut self, filters: &[FilterOp]) {
        if filters.is_empty() {
            return;
        }
        self.scene_flags |= SCENE_FLAG_HAS_FILTER;
        self.buf.push(TAG_LAYER_FILTER);
        self.write_filter_ops(filters);
    }

    fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, clip: Option<ClipShape>) {
        if blend != BlendModeKind::Normal {
            self.scene_flags |= SCENE_FLAG_NON_SOURCE_OVER;
        }
        let m = self.current_transform();
        self.buf.push(TAG_PUSH_LAYER);
        // KSC0 v19 encodes mix in low byte and peniko::Compose (SrcOver = 3) in high byte.
        let mix = blend_mode_to_peniko_mix(blend);
        let blend_word = u16::from(mix) | (3u16 << 8);
        self.push_u16(blend_word);
        self.push_f32(alpha.clamp(0.0, 1.0));
        self.write_transform(m);
        let fallback = ClipShape::Rect(PhysicalRect {
            x: -LAYER_CLIP_BOUND,
            y: -LAYER_CLIP_BOUND,
            width: LAYER_CLIP_BOUND * 2.0,
            height: LAYER_CLIP_BOUND * 2.0,
        });
        self.write_clip_shape(clip.unwrap_or(fallback));
        self.op_count = self.op_count.saturating_add(1);
        self.layer_depth += 1;
    }

    fn pop_layer(&mut self) {
        self.buf.push(TAG_POP_LAYER);
        self.op_count = self.op_count.saturating_add(1);
        self.layer_depth -= 1;
    }

    fn push_backdrop_filter(&mut self, clip: ClipShape, filters: &[FilterOp]) {
        if !filters.is_empty() {
            self.scene_flags |= SCENE_FLAG_HAS_FILTER;
            self.buf.push(TAG_BACKDROP_FILTER);
            self.write_filter_ops(filters);
        }
        // ReplayVisitor consumes pending_backdrop_filter on TAG_PUSH_LAYER, not clip layers.
        self.push_layer(BlendModeKind::Normal, 1.0, Some(clip));
    }

    fn pop_backdrop_filter(&mut self) {
        self.pop_layer();
    }

    fn set_viewport_scroll(&mut self, scroll_x: f32, scroll_y: f32) {
        let to_u32 = |v: f32| {
            if v.is_finite() && v > 0.0 {
                v.round().min(u32::MAX as f32) as u32
            } else {
                0
            }
        };
        self.set_scroll(to_u32(scroll_x), to_u32(scroll_y));
    }

    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
        let m = self.current_transform();
        self.buf.push(TAG_FILL);
        self.buf.push(0);
        self.write_transform(m);
        self.buf.push(0);
        self.write_solid_paint(color);
        self.write_rect(rect);
        self.op_count = self.op_count.saturating_add(1);
        self.record_opaque_background(rect, color);
    }

    fn fill_rounded_rect(&mut self, rect: PhysicalRect, radii: [f32; 4], color: Rgba8) {
        if radii.iter().all(|&r| r <= 0.0) {
            self.fill_rect(rect, color);
            return;
        }
        self.write_rounded_path(rect, radii);
        self.begin_fill(color);
        write_path(&mut self.buf, &self.path_scratch);
        self.op_count = self.op_count.saturating_add(1);
    }

    fn stroke_rect(&mut self, rect: PhysicalRect, width: f32, color: Rgba8) {
        let m = self.current_transform();
        self.buf.push(TAG_STROKE);
        self.push_f32(width);
        self.push_f32(4.0);
        self.buf.push(0);
        self.buf.push(0);
        self.push_f32(0.0);
        self.buf.push(0);
        self.write_transform(m);
        self.buf.push(0);
        self.write_solid_paint(color);
        self.write_rect(rect);
        self.op_count = self.op_count.saturating_add(1);
    }

    fn fill_path(&mut self, path: &BezPath, color: Rgba8) {
        self.begin_fill(color);
        write_path(&mut self.buf, path);
        self.op_count = self.op_count.saturating_add(1);
    }

    fn stroke_path(&mut self, path: &BezPath, width: f32, color: Rgba8) {
        let m = self.current_transform();
        self.buf.push(TAG_STROKE);
        self.push_f32(width);
        self.push_f32(4.0);
        self.buf.push(0);
        self.buf.push(0);
        self.push_f32(0.0);
        self.buf.push(0);
        self.write_transform(m);
        self.buf.push(0);
        self.write_solid_paint(color);
        write_path(&mut self.buf, path);
        self.op_count = self.op_count.saturating_add(1);
    }

    fn draw_box_shadow(&mut self, shadow: BoxShadowParams) {
        let m = self.current_transform();
        self.buf.push(TAG_BOX_SHADOW);
        self.write_transform(m);
        self.push_f32(shadow.rect.x);
        self.push_f32(shadow.rect.y);
        self.push_f32(shadow.rect.x + shadow.rect.width);
        self.push_f32(shadow.rect.y + shadow.rect.height);
        let radii_xy = shadow.radii_xy.unwrap_or_else(|| {
            let mut pairs = [0.0_f32; 8];
            for (index, radius) in shadow.radii.iter().enumerate() {
                pairs[index * 2] = *radius;
                pairs[index * 2 + 1] = *radius;
            }
            pairs
        });
        for pair in radii_xy.as_chunks::<2>().0 {
            self.push_f32(pair[0]);
            self.push_f32(pair[1]);
        }
        self.push_f32(shadow.offset_x);
        self.push_f32(shadow.offset_y);
        self.push_f32(shadow.spread_radius);
        self.push_f32(shadow.blur_radius * 0.5);
        self.buf.extend_from_slice(&shadow.color.0);
        self.buf.push(if shadow.inset { 2 } else { 0 });
        self.op_count = self.op_count.saturating_add(1);
    }

    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        if run.glyphs.is_empty() {
            return;
        }
        self.used_fonts.insert(run.font_id);
        let m = self.current_transform();
        let can_compact = run
            .glyphs
            .iter()
            .all(|g| g.glyph_id <= u16::MAX as u32 && (g.y - run.baseline_y).abs() <= 1e-3);
        if can_compact {
            self.buf.push(TAG_GLYPH_RUN_COMPACT);
            self.push_u32(run.font_id);
            self.push_f32(run.font_size_px);
            self.push_u16(0);
            self.write_transform(m);
            self.write_solid_paint(run.color);
            self.push_f32(run.baseline_y);
            self.push_u32(run.glyphs.len() as u32);
            for g in run.glyphs {
                self.push_u16(g.glyph_id as u16);
                self.push_f32(g.x);
            }
        } else {
            self.buf.push(TAG_GLYPH_RUN);
            self.push_u32(run.font_id);
            self.push_f32(run.font_size_px);
            self.push_u16(0);
            self.write_transform(m);
            self.write_solid_paint(run.color);
            self.push_u32(run.glyphs.len() as u32);
            for g in run.glyphs {
                self.push_u32(g.glyph_id);
                self.push_f32(g.x);
                self.push_f32(g.y);
            }
        }
        self.op_count = self.op_count.saturating_add(1);
    }

    fn draw_form_control_text(&mut self, rect: PhysicalRect, text: &str, color: Rgba8) {
        let text = truncate_utf8_bytes(text, u16::MAX as usize);
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            return;
        }
        let height = if rect.height.is_finite() {
            rect.height.max(1.0)
        } else {
            16.0
        };
        let x = if rect.x.is_finite() { rect.x } else { 0.0 };
        let baseline_y = if rect.y.is_finite() {
            rect.y + rect.height.max(0.0)
        } else {
            0.0
        };
        if self.draw_form_control_glyphs(text, x, baseline_y, height, color) {
            return;
        }
        if self.form_control_font.is_some() {
            self.used_fonts.insert(FORM_CONTROL_FONT_ID);
        }
        let m = self.current_transform();
        self.buf.push(TAG_TEXT_RUN);
        self.push_u32(FORM_CONTROL_FONT_ID);
        self.push_f32(height.clamp(1.0, 256.0));
        self.push_u16(0);
        self.write_transform(m);
        self.write_solid_paint(color);
        self.push_i16(to_q3_clamped(x));
        self.push_i16(to_q3_clamped(baseline_y));
        self.push_u16(bytes.len() as u16);
        self.buf.extend_from_slice(bytes);
        self.push_u16(0);
        self.buf.push(0);
        self.op_count = self.op_count.saturating_add(1);
    }

    fn draw_linear_gradient(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.draw_linear_gradient_impl(rect, start, end, stops, false);
    }

    fn draw_radial_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.draw_radial_gradient_impl(rect, center, radii, stops, false);
    }

    fn draw_conic_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
    ) {
        self.draw_conic_gradient_impl(rect, center, angle_deg, stops, false);
    }

    fn draw_linear_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.draw_linear_gradient_impl(rect, start, end, stops, true);
    }

    fn draw_radial_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.draw_radial_gradient_impl(rect, center, radii, stops, true);
    }

    fn draw_conic_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
    ) {
        self.draw_conic_gradient_impl(rect, center, angle_deg, stops, true);
    }

    fn draw_image_ref(&mut self, rect: PhysicalRect, image_hash: u64) {
        if !(rect.width > 0.0 && rect.height > 0.0) {
            return;
        }
        self.used_images.insert(image_hash);
        let (img_w, img_h) = self
            .image_dims
            .get(&image_hash)
            .copied()
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| (f64::from(w), f64::from(h)))
            .unwrap_or((f64::from(rect.width), f64::from(rect.height)));
        let local = [
            f64::from(rect.width) / img_w,
            0.0,
            0.0,
            f64::from(rect.height) / img_h,
            f64::from(rect.x),
            f64::from(rect.y),
        ];
        let m = multiply_affine(self.current_transform(), local);
        self.buf.push(TAG_FILL);
        self.buf.push(0);
        self.write_transform(m);
        self.buf.push(0);
        self.buf.push(PAINT_IMAGE);
        self.push_u64(image_hash);
        self.last_solid_paint = None;
        self.write_rect(PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: img_w as f32,
            height: img_h as f32,
        });
        self.op_count = self.op_count.saturating_add(1);
    }

    fn fill_image_repeat(
        &mut self,
        area: PhysicalRect,
        tile: PhysicalRect,
        image_hash: u64,
    ) -> bool {
        if !(area.width > 0.0 && area.height > 0.0 && tile.width > 0.0 && tile.height > 0.0) {
            return true;
        }
        let Some((w, h)) = self
            .image_dims
            .get(&image_hash)
            .copied()
            .filter(|&(w, h)| w > 0 && h > 0)
        else {
            return false;
        };
        let (img_w, img_h) = (f64::from(w), f64::from(h));
        let (sx, sy) = (w as f32 / tile.width, h as f32 / tile.height);
        let mapped = PhysicalRect {
            x: (area.x - tile.x) * sx,
            y: (area.y - tile.y) * sy,
            width: area.width * sx,
            height: area.height * sy,
        };
        if !mapped.x.is_finite()
            || !mapped.y.is_finite()
            || !mapped.width.is_finite()
            || !mapped.height.is_finite()
        {
            return true;
        }
        self.used_images.insert(image_hash);
        let local = [
            f64::from(tile.width) / img_w,
            0.0,
            0.0,
            f64::from(tile.height) / img_h,
            f64::from(tile.x),
            f64::from(tile.y),
        ];
        let m = multiply_affine(self.current_transform(), local);
        self.buf.push(TAG_FILL);
        self.buf.push(0);
        self.write_transform(m);
        self.buf.push(0);
        self.buf.push(PAINT_IMAGE);
        self.push_u64(image_hash);
        self.last_solid_paint = None;
        self.write_rect(mapped);
        self.op_count = self.op_count.saturating_add(1);
        true
    }

    fn draw_canvas_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        if let Some(drawer) = self.canvas_drawer {
            return drawer(node, rect, self);
        }
        false
    }

    fn begin_part(&mut self, node: NodeId, part: PaintPartKind) {
        if !self.emit_parts {
            return;
        }
        let Some(code) = part_kind_to_scene_code(part) else {
            self.part_markers.push(false);
            return;
        };
        self.buf.push(TAG_PART);
        self.buf.push(1);
        self.push_u64(u64::from(node.raw()));
        self.buf.push(code);
        self.part_markers.push(true);
    }

    fn end_part(&mut self) {
        if !self.emit_parts {
            return;
        }
        if self.part_markers.pop().unwrap_or(false) {
            self.buf.push(TAG_PART);
            self.buf.push(0);
        }
    }
}

fn to_q3_clamped(value: f32) -> i16 {
    if !value.is_finite() {
        return 0;
    }
    let scaled = (value * Q3_SCALE).round();
    scaled.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

fn truncate_utf8_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[inline]
fn blend_mode_to_peniko_mix(blend: BlendModeKind) -> u8 {
    match blend {
        BlendModeKind::Normal => 0,
        BlendModeKind::Multiply => 1,
        BlendModeKind::Screen => 2,
        BlendModeKind::Overlay => 3,
        BlendModeKind::Darken => 4,
        BlendModeKind::Lighten => 5,
        BlendModeKind::ColorDodge => 6,
        BlendModeKind::ColorBurn => 7,
        BlendModeKind::HardLight => 8,
        BlendModeKind::SoftLight => 9,
        BlendModeKind::Difference => 10,
        BlendModeKind::Exclusion => 11,
        BlendModeKind::Hue => 12,
        BlendModeKind::Saturation => 13,
        BlendModeKind::Color => 14,
        BlendModeKind::Luminosity => 15,
    }
}

#[inline]
fn part_kind_to_scene_code(part: PaintPartKind) -> Option<u8> {
    match part {
        PaintPartKind::Background => Some(0),
        PaintPartKind::Border => Some(1),
        PaintPartKind::Outline => Some(2),
        PaintPartKind::TableBorder => Some(3),
        PaintPartKind::TableRowBackground => Some(4),
        PaintPartKind::TextDecoration => Some(5),
        PaintPartKind::Marker => Some(6),
        PaintPartKind::Checkbox { checked: false } => Some(7),
        PaintPartKind::Checkbox { checked: true } => Some(8),
        PaintPartKind::Radio { checked: false } => Some(9),
        PaintPartKind::Radio { checked: true } => Some(10),
        PaintPartKind::Iframe => Some(11),
        PaintPartKind::Text
        | PaintPartKind::Image
        | PaintPartKind::Svg
        | PaintPartKind::Canvas
        | PaintPartKind::FormControl => None,
    }
}

#[inline]
fn fits_q3(value: f32) -> bool {
    value.is_finite() && (-Q3_MAX_ABS..=Q3_MAX_ABS).contains(&value)
}

#[inline]
fn to_q3(value: f32) -> i16 {
    (value * Q3_SCALE).round() as i16
}

fn write_path(buf: &mut Vec<u8>, path: &BezPath) {
    buf.push(PATH_PREC_F32);
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                buf.push(PATH_MOVE);
                buf.extend_from_slice(&(p.x as f32).to_le_bytes());
                buf.extend_from_slice(&(p.y as f32).to_le_bytes());
            }
            PathEl::LineTo(p) => {
                buf.push(PATH_LINE);
                buf.extend_from_slice(&(p.x as f32).to_le_bytes());
                buf.extend_from_slice(&(p.y as f32).to_le_bytes());
            }
            PathEl::QuadTo(p1, p2) => {
                buf.push(PATH_QUAD);
                buf.extend_from_slice(&(p1.x as f32).to_le_bytes());
                buf.extend_from_slice(&(p1.y as f32).to_le_bytes());
                buf.extend_from_slice(&(p2.x as f32).to_le_bytes());
                buf.extend_from_slice(&(p2.y as f32).to_le_bytes());
            }
            PathEl::CurveTo(p1, p2, p3) => {
                buf.push(PATH_CURVE);
                buf.extend_from_slice(&(p1.x as f32).to_le_bytes());
                buf.extend_from_slice(&(p1.y as f32).to_le_bytes());
                buf.extend_from_slice(&(p2.x as f32).to_le_bytes());
                buf.extend_from_slice(&(p2.y as f32).to_le_bytes());
                buf.extend_from_slice(&(p3.x as f32).to_le_bytes());
                buf.extend_from_slice(&(p3.y as f32).to_le_bytes());
            }
            PathEl::ClosePath => buf.push(PATH_CLOSE),
        }
    }
    buf.push(PATH_END);
}

/// Deterministic FNV-like 64-bit hash shared with the engine font key formulas.
pub fn fx_hash_u64(bytes: &[u8]) -> u64 {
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
        h = (h ^ u64::from(b)).wrapping_mul(K);
    }
    h ^ (bytes.len() as u64)
}

/// Mix a blob hash and a face index the same way the renderer derives font data keys.
pub fn mix64(hash: u64, id: u32) -> u64 {
    let mut h = hash ^ u64::from(id).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h.wrapping_mul(0x94D0_49BB_1331_11EB)
}

/// Renderer key that resolves a font metadata entry to its data bytes.
pub fn font_data_key(blob_hash: u64, face_index: u32) -> u64 {
    mix64(blob_hash, face_index)
}

/// Stable font hash for empty variation coordinates, matching core's mix_coord_hash.
pub fn stable_font_hash(blob_hash: u64) -> u64 {
    let mut h = blob_hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h.wrapping_mul(0x94D0_49BB_1331_11EB)
}

fn multiply_affine(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PaintGlyph;
    use wave_dom::NodeId;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn header_encodes_40_byte_v19_fields() {
        let mut sink = Ksc0Sink::new(800, 600, false);
        sink.set_scroll(10, 25);
        sink.fill_rect(rect(0.0, 0.0, 20.0, 10.0), Rgba8::WHITE);
        let bytes = sink.finish();
        assert_eq!(&bytes[0..4], b"KSC0");
        assert_eq!(u32_at(bytes, 4), WIRE_VERSION);
        assert_eq!(u32_at(bytes, 8), 800);
        assert_eq!(u32_at(bytes, 12), 600);
        assert_eq!(u32_at(bytes, 16), 10);
        assert_eq!(u32_at(bytes, 20), 25);
        assert_eq!(u32_at(bytes, 24), 1);
        assert_eq!(u32_at(bytes, 28), 0);
        assert_eq!(u32_at(bytes, 36), 600);
        assert_eq!(bytes[HEADER_SIZE], TAG_SCENE_META);
    }

    #[test]
    fn render_region_writes_header_and_resets_to_viewport() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.set_render_region(12, 50);
        let bytes = sink.finish();
        assert_eq!(u32_at(bytes, 32), 12);
        assert_eq!(u32_at(bytes, 36), 50);

        sink.reset(320, 240, false);
        let bytes = sink.finish();
        assert_eq!(u32_at(bytes, 32), 0);
        assert_eq!(u32_at(bytes, 36), 240);
    }

    #[test]
    fn scene_flags_opaque_bg_when_fill_covers_viewport() {
        let mut partial = Ksc0Sink::new(100, 100, false);
        partial.fill_rect(rect(0.0, 0.0, 100.0, 50.0), Rgba8::WHITE);
        let bytes = partial.finish();
        assert_eq!(u32_at(bytes, HEADER_SIZE + 1) & SCENE_FLAG_OPAQUE_BG, 0);

        let mut transparent = Ksc0Sink::new(100, 100, false);
        transparent.fill_rect(rect(0.0, 0.0, 100.0, 100.0), Rgba8::TRANSPARENT);
        let bytes = transparent.finish();
        assert_eq!(u32_at(bytes, HEADER_SIZE + 1) & SCENE_FLAG_OPAQUE_BG, 0);

        let mut full = Ksc0Sink::new(100, 100, false);
        full.fill_rect(rect(0.0, 0.0, 100.0, 100.0), Rgba8::new(1, 2, 3, 255));
        let bytes = full.finish();
        assert_ne!(u32_at(bytes, HEADER_SIZE + 1) & SCENE_FLAG_OPAQUE_BG, 0);

        let mut clipped = Ksc0Sink::new(100, 100, false);
        clipped.push_clip(ClipShape::Rect(rect(0.0, 0.0, 100.0, 100.0)));
        clipped.fill_rect(rect(0.0, 0.0, 100.0, 100.0), Rgba8::WHITE);
        clipped.pop_clip();
        let bytes = clipped.finish();
        assert_eq!(u32_at(bytes, HEADER_SIZE + 1) & SCENE_FLAG_OPAQUE_BG, 0);

        let mut transformed = Ksc0Sink::new(100, 100, false);
        transformed.push_transform([1.0, 0.0, 0.0, 1.0, 10.0, 0.0]);
        transformed.fill_rect(rect(0.0, 0.0, 100.0, 100.0), Rgba8::WHITE);
        transformed.pop_transform();
        let bytes = transformed.finish();
        assert_eq!(u32_at(bytes, HEADER_SIZE + 1) & SCENE_FLAG_OPAQUE_BG, 0);
    }

    #[test]
    fn iframe_part_emits_wire_code_11() {
        let node = NodeId::from_index(1).expect("node id");
        let mut sink = Ksc0Sink::new(100, 100, true);
        sink.begin_part(node, PaintPartKind::Iframe);
        sink.end_part();
        let bytes = sink.finish();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_PART);
        assert_eq!(bytes[start + 1], 1);
        assert_eq!(bytes[start + 10], 11);
        assert_eq!(bytes[start + 11], TAG_PART);
        assert_eq!(bytes[start + 12], 0);
    }

    #[test]
    fn same_as_prev_dedups_consecutive_solid_fills() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.fill_rect(rect(0.0, 0.0, 10.0, 10.0), Rgba8::BLACK);
        let first_end = sink.buf.len();
        sink.fill_rect(rect(10.0, 0.0, 10.0, 10.0), Rgba8::BLACK);
        assert!(sink.buf[first_end..].contains(&PAINT_SAME_AS_PREV));
    }

    #[test]
    fn compact_glyph_run_used_for_u16_glyphs_on_one_baseline() {
        let mut sink = Ksc0Sink::new(200, 100, false);
        let glyphs = [PaintGlyph {
            glyph_id: 42,
            x: 10.0,
            y: 16.0,
            source_start: 0,
            source_end: 1,
        }];
        sink.draw_glyph_run(PaintGlyphRun {
            font_id: 1,
            font_size_px: 16.0,
            color: Rgba8::BLACK,
            baseline_y: 16.0,
            is_vertical: false,
            glyphs: &glyphs,
        });
        let bytes = sink.finish();
        assert_eq!(bytes[HEADER_SIZE + 5], TAG_GLYPH_RUN_COMPACT);
    }

    #[test]
    fn rect_clip_emits_rect_clip_marker_first() {
        let mut sink = Ksc0Sink::new(200, 200, false);
        sink.push_clip(ClipShape::Rect(rect(1.0, 2.0, 30.0, 40.0)));
        sink.pop_clip();
        let bytes = sink.finish();
        assert_eq!(bytes[HEADER_SIZE + 5], TAG_RECT_CLIP);
        assert_eq!(bytes[HEADER_SIZE + 6], TAG_PUSH_CLIP_LAYER);
    }

    #[test]
    fn scene_flags_track_blend_filter_and_unbalanced_layers() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.push_layer(BlendModeKind::Multiply, 0.5, None);
        sink.push_backdrop_filter(
            ClipShape::Rect(rect(0.0, 0.0, 50.0, 50.0)),
            &[FilterOp::GaussianBlur(4.0)],
        );
        sink.pop_backdrop_filter();
        let bytes = sink.finish();
        let flags = u32_at(bytes, HEADER_SIZE + 1);
        assert_ne!(flags & SCENE_FLAG_NON_SOURCE_OVER, 0);
        assert_ne!(flags & SCENE_FLAG_HAS_FILTER, 0);
        assert_ne!(flags & SCENE_FLAG_UNBALANCED, 0);
    }

    #[test]
    fn layer_filter_emits_tag_before_push_layer_and_sets_flag() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.push_layer_filter(&[FilterOp::GaussianBlur(2.0)]);
        sink.push_layer(BlendModeKind::Normal, 1.0, None);
        sink.pop_layer();
        let bytes = sink.finish();
        assert_eq!(bytes[HEADER_SIZE + 5], TAG_LAYER_FILTER);
        let flags = u32_at(bytes, HEADER_SIZE + 1);
        assert_ne!(flags & SCENE_FLAG_HAS_FILTER, 0);
    }

    #[test]
    fn part_kinds_map_to_exact_scene_part_codes() {
        let expected = [
            (PaintPartKind::Background, Some(0)),
            (PaintPartKind::Border, Some(1)),
            (PaintPartKind::Outline, Some(2)),
            (PaintPartKind::TableBorder, Some(3)),
            (PaintPartKind::TableRowBackground, Some(4)),
            (PaintPartKind::TextDecoration, Some(5)),
            (PaintPartKind::Marker, Some(6)),
            (PaintPartKind::Checkbox { checked: false }, Some(7)),
            (PaintPartKind::Checkbox { checked: true }, Some(8)),
            (PaintPartKind::Radio { checked: false }, Some(9)),
            (PaintPartKind::Radio { checked: true }, Some(10)),
            (PaintPartKind::Iframe, Some(11)),
            (PaintPartKind::Text, None),
            (PaintPartKind::Image, None),
            (PaintPartKind::Svg, None),
            (PaintPartKind::Canvas, None),
            (PaintPartKind::FormControl, None),
        ];
        for (part, code) in expected {
            assert_eq!(part_kind_to_scene_code(part), code, "{part:?}");
        }
    }

    #[test]
    fn non_scene_part_kinds_emit_no_part_markers() {
        let node = NodeId::from_index(1).expect("node id");
        let mut sink = Ksc0Sink::new(100, 100, true);
        sink.begin_part(node, PaintPartKind::Text);
        sink.end_part();
        sink.begin_part(node, PaintPartKind::Image);
        sink.end_part();
        let bytes = sink.finish();
        assert_eq!(bytes[HEADER_SIZE], TAG_SCENE_META);
        assert_eq!(bytes.len(), HEADER_SIZE + 5);
    }

    fn f32_at(bytes: &[u8], offset: usize) -> f32 {
        f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn u16_at(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
    }

    fn i16_at(bytes: &[u8], offset: usize) -> i16 {
        i16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
    }

    fn stop(offset: f32, color: Rgba8) -> GradientStop {
        GradientStop { offset, color }
    }

    #[test]
    fn conic_gradient_starts_at_top_and_encodes_repeat_extend() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_conic_gradient(rect(0.0, 0.0, 50.0, 50.0), [25.0, 25.0], 0.0, &[]);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_FILL);
        assert_eq!(bytes[start + 4], PAINT_GRADIENT);
        assert_eq!(bytes[start + 5], 2);
        assert_eq!(bytes[start + 6], 1);
        let start_angle = f32_at(&bytes, start + 18);
        let end_angle = f32_at(&bytes, start + 22);
        assert!((start_angle + core::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert!((end_angle - start_angle - core::f32::consts::TAU).abs() < 1e-5);
        let mut repeat = Ksc0Sink::new(100, 100, false);
        repeat.draw_conic_gradient_repeating(rect(0.0, 0.0, 50.0, 50.0), [25.0, 25.0], 90.0, &[]);
        let repeat_bytes = repeat.finish().to_vec();
        assert_eq!(repeat_bytes[start + 6], 1);
    }

    #[test]
    fn explicit_repeating_flag_controls_extend_without_periodic_heuristic() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let palindrome = [stop(0.0, red), stop(0.5, blue), stop(1.0, red)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_linear_gradient(
            rect(0.0, 0.0, 50.0, 50.0),
            [0.0, 0.0],
            [50.0, 0.0],
            &palindrome,
        );
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start + 6], 0);
        let mut repeat = Ksc0Sink::new(100, 100, false);
        repeat.draw_linear_gradient_repeating(
            rect(0.0, 0.0, 50.0, 50.0),
            [0.0, 0.0],
            [50.0, 0.0],
            &palindrome,
        );
        let repeat_bytes = repeat.finish().to_vec();
        assert_eq!(repeat_bytes[start + 6], 1);
    }

    #[test]
    fn repeating_gradient_period_normalizes_geometry_and_stops() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(0.25, red), stop(0.75, blue)];
        let start = HEADER_SIZE + 5;

        let mut linear = Ksc0Sink::new(100, 100, false);
        linear.draw_linear_gradient_repeating(
            rect(0.0, 0.0, 100.0, 50.0),
            [0.0, 0.0],
            [100.0, 0.0],
            &stops,
        );
        let bytes = linear.finish().to_vec();
        assert_eq!(bytes[start + 6], 1);
        assert!((f32_at(&bytes, start + 10) - 25.0).abs() < 1e-3);
        assert!((f32_at(&bytes, start + 18) - 75.0).abs() < 1e-3);
        assert_eq!(u16_at(&bytes, start + 26), 2);
        assert!(f32_at(&bytes, start + 28).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 49) - 1.0).abs() < 1e-4);

        let mut radial = Ksc0Sink::new(100, 100, false);
        radial.draw_radial_gradient_repeating(
            rect(0.0, 0.0, 100.0, 100.0),
            [50.0, 50.0],
            [100.0, 100.0],
            &stops,
        );
        let bytes = radial.finish().to_vec();
        assert_eq!(bytes[start + 6], 1);
        assert!((f32_at(&bytes, start + 18) - 25.0).abs() < 1e-3);
        assert!((f32_at(&bytes, start + 30) - 75.0).abs() < 1e-3);
        assert_eq!(u16_at(&bytes, start + 34), 2);

        let mut conic = Ksc0Sink::new(100, 100, false);
        conic.draw_conic_gradient_repeating(
            rect(0.0, 0.0, 100.0, 100.0),
            [50.0, 50.0],
            0.0,
            &stops,
        );
        let bytes = conic.finish().to_vec();
        assert_eq!(bytes[start + 6], 1);
        let base = -core::f32::consts::FRAC_PI_2;
        let start_angle = f32_at(&bytes, start + 18);
        let end_angle = f32_at(&bytes, start + 22);
        assert!((start_angle - (base + 0.25 * core::f32::consts::TAU)).abs() < 1e-4);
        assert!((end_angle - (base + 0.75 * core::f32::consts::TAU)).abs() < 1e-4);
        assert_eq!(u16_at(&bytes, start + 26), 2);
    }

    #[test]
    fn out_of_range_linear_stops_scale_endpoints() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(0.0, red), stop(2.0, blue)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_linear_gradient(
            rect(0.0, 0.0, 100.0, 100.0),
            [0.0, 0.0],
            [0.0, 100.0],
            &stops,
        );
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start + 6], 0);
        assert!(f32_at(&bytes, start + 14).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 22) - 200.0).abs() < 1e-3);
        assert_eq!(u16_at(&bytes, start + 26), 2);
        assert!(f32_at(&bytes, start + 28).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 49) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn out_of_range_radial_stops_crop_and_scale() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(-0.5, red), stop(0.5, blue)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_radial_gradient(
            rect(0.0, 0.0, 100.0, 100.0),
            [50.0, 50.0],
            [100.0, 100.0],
            &stops,
        );
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert!(f32_at(&bytes, start + 18).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 30) - 50.0).abs() < 1e-3);
        assert_eq!(u16_at(&bytes, start + 34), 2);
        assert!(f32_at(&bytes, start + 36).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 41) - 0.502).abs() < 0.01);
        assert!((f32_at(&bytes, start + 49) - 0.502).abs() < 0.01);
        assert!((f32_at(&bytes, start + 57) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn conic_non_repeating_out_of_range_stops_window_to_unit_turn() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(0.0, red), stop(1.25, blue)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_conic_gradient(rect(0.0, 0.0, 100.0, 100.0), [50.0, 50.0], 0.0, &stops);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        let start_angle = f32_at(&bytes, start + 18);
        let end_angle = f32_at(&bytes, start + 22);
        assert!((end_angle - start_angle - core::f32::consts::TAU).abs() < 1e-4);
        assert_eq!(u16_at(&bytes, start + 26), 2);
        assert!(f32_at(&bytes, start + 28).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 49) - 1.0).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 54) - 0.2).abs() < 0.01);
        assert!((f32_at(&bytes, start + 62) - 0.8).abs() < 0.01);
    }

    #[test]
    fn non_repeating_flat_stops_keep_hard_stop() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(0.5, red), stop(0.5, blue)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_linear_gradient(rect(0.0, 0.0, 50.0, 50.0), [0.0, 0.0], [50.0, 0.0], &stops);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_FILL);
        assert_eq!(bytes[start + 4], PAINT_GRADIENT);
        assert_eq!(bytes[start + 6], 0);
        assert_eq!(u16_at(&bytes, start + 26), 2);
        assert!((f32_at(&bytes, start + 28) - 0.5).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 49) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn flat_zero_stops_render_last_color() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(0.0, red), stop(0.0, blue)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_linear_gradient(rect(0.0, 0.0, 50.0, 50.0), [0.0, 0.0], [50.0, 0.0], &stops);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_FILL);
        assert_eq!(bytes[start + 4], PAINT_SOLID);
        assert_eq!(&bytes[start + 5..start + 9], &blue.0);
    }

    #[test]
    fn flat_one_stops_render_first_color() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(1.0, red), stop(1.0, blue)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_linear_gradient(rect(0.0, 0.0, 50.0, 50.0), [0.0, 0.0], [50.0, 0.0], &stops);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_FILL);
        assert_eq!(bytes[start + 4], PAINT_SOLID);
        assert_eq!(&bytes[start + 5..start + 9], &red.0);
    }

    #[test]
    fn windowed_gradient_preserves_boundary_hard_stops() {
        let red = Rgba8::new(255, 0, 0, 255);
        let green = Rgba8::new(0, 255, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let raw = [
            stop(-0.5, red),
            stop(0.0, green),
            stop(0.0, blue),
            stop(0.5, red),
        ];
        let mut out = [ZERO_GRADIENT_STOP; MAX_GRADIENT_STOPS];
        let len = window_gradient_stops(&raw, 0.0, 0.5, &mut out);
        assert_eq!(len, 3);
        assert_eq!(out[0].offset, 0.0);
        assert_eq!(out[0].color, green);
        assert_eq!(out[1].offset, 0.0);
        assert_eq!(out[1].color, blue);
        assert_eq!(out[2].offset, 1.0);
        assert_eq!(out[2].color, red);
    }

    #[test]
    fn form_control_text_shapes_glyph_run_when_font_configured() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../engine/public/fonts/Arimo.ttf"
        );
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let color = Rgba8::new(255, 0, 0, 255);
        let mut sink = Ksc0Sink::new(200, 100, false);
        sink.set_form_control_font(3, bytes, 0);
        sink.draw_form_control_text(rect(10.0, 20.0, 100.0, 20.0), "hello", color);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert!(
            bytes[start] == TAG_GLYPH_RUN_COMPACT || bytes[start] == TAG_GLYPH_RUN,
            "expected glyph run tag, got {}",
            bytes[start]
        );
        assert_eq!(u32_at(&bytes, start + 1), 3);
        let count = if bytes[start] == TAG_GLYPH_RUN_COMPACT {
            u32_at(&bytes, start + 21)
        } else {
            u32_at(&bytes, start + 17)
        };
        assert!(count > 0, "expected shaped glyphs");
        assert_eq!(sink.op_count(), 1);
        let resource_offset = u32_at(&bytes, 28) as usize;
        assert_ne!(resource_offset, 0);
        assert_eq!(u32_at(&bytes, resource_offset), 1);
    }

    #[test]
    fn degenerate_gradient_span_fills_last_stop_color() {
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let stops = [stop(0.5, red), stop(0.5, blue)];
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_linear_gradient_repeating(
            rect(0.0, 0.0, 50.0, 50.0),
            [0.0, 0.0],
            [50.0, 0.0],
            &stops,
        );
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_FILL);
        assert_eq!(bytes[start + 4], PAINT_SOLID);
        assert_eq!(&bytes[start + 5..start + 9], &blue.0);
    }

    #[test]
    fn gradient_stop_count_capped_at_max() {
        let red = Rgba8::new(255, 0, 0, 255);
        let stops: Vec<GradientStop> = (0..300)
            .map(|index| stop(index as f32 / 300.0, red))
            .collect();
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_linear_gradient(rect(0.0, 0.0, 50.0, 50.0), [0.0, 0.0], [50.0, 0.0], &stops);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(u16_at(&bytes, start + 26), MAX_GRADIENT_STOPS as u16);
    }

    #[test]
    fn layer_without_clip_uses_unbounded_fallback_rect() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.push_layer(BlendModeKind::Normal, 0.5, None);
        sink.pop_layer();
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_PUSH_LAYER);
        assert_eq!(bytes[start + 8], PATH_PREC_RECT_F32);
        assert!((f32_at(&bytes, start + 9) + LAYER_CLIP_BOUND).abs() < 1.0);
        assert!((f32_at(&bytes, start + 13) + LAYER_CLIP_BOUND).abs() < 1.0);
        assert!((f32_at(&bytes, start + 17) - LAYER_CLIP_BOUND).abs() < 1.0);
        assert!((f32_at(&bytes, start + 21) - LAYER_CLIP_BOUND).abs() < 1.0);
    }

    #[test]
    fn box_shadow_encodes_elliptical_radii_pairs() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_box_shadow(BoxShadowParams {
            rect: rect(0.0, 0.0, 10.0, 10.0),
            radii: [4.0; 4],
            radii_xy: Some([10.0, 5.0, 8.0, 4.0, 6.0, 3.0, 2.0, 1.0]),
            offset_x: 1.0,
            offset_y: 2.0,
            blur_radius: 4.0,
            spread_radius: 0.0,
            color: Rgba8::BLACK,
            inset: false,
        });
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_BOX_SHADOW);
        assert!((f32_at(&bytes, start + 18) - 10.0).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 22) - 5.0).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 42) - 2.0).abs() < 1e-4);
        assert!((f32_at(&bytes, start + 46) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn form_control_text_emits_text_run() {
        let color = Rgba8::new(255, 0, 0, 255);
        let mut sink = Ksc0Sink::new(200, 100, false);
        sink.draw_form_control_text(rect(10.0, 20.0, 100.0, 20.0), "hello", color);
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_TEXT_RUN);
        assert_eq!(u32_at(&bytes, start + 1), FORM_CONTROL_FONT_ID);
        assert!((f32_at(&bytes, start + 5) - 20.0).abs() < 1e-4);
        assert_eq!(u16_at(&bytes, start + 9), 0);
        assert_eq!(bytes[start + 11], TXFORM_IDENTITY);
        assert_eq!(bytes[start + 12], PAINT_SOLID);
        assert_eq!(&bytes[start + 13..start + 17], &color.0);
        assert_eq!(i16_at(&bytes, start + 17), 80);
        assert_eq!(i16_at(&bytes, start + 19), 320);
        assert_eq!(u16_at(&bytes, start + 21), 5);
        assert_eq!(&bytes[start + 23..start + 28], b"hello");
        assert_eq!(u16_at(&bytes, start + 28), 0);
        assert_eq!(bytes[start + 30], 0);
        assert_eq!(sink.op_count(), 1);
    }

    #[test]
    fn form_control_text_empty_is_noop() {
        let mut sink = Ksc0Sink::new(200, 100, false);
        sink.draw_form_control_text(rect(10.0, 20.0, 100.0, 20.0), "", Rgba8::BLACK);
        assert_eq!(sink.op_count(), 0);
    }

    #[test]
    fn elliptical_radial_gradient_uses_scaled_brush_transform() {
        let mut sink = Ksc0Sink::new(200, 100, false);
        sink.draw_radial_gradient(
            rect(0.0, 0.0, 200.0, 100.0),
            [100.0, 50.0],
            [100.0, 50.0],
            &[],
        );
        let bytes = sink.finish().to_vec();
        let start = HEADER_SIZE + 5;
        assert_eq!(bytes[start], TAG_FILL);
        assert_eq!(bytes[start + 3], 1, "brush transform flag");
        assert!((f32_at(&bytes, start + 4) - 1.0).abs() < 1e-5);
        assert!((f32_at(&bytes, start + 16) - 0.5).abs() < 1e-5);
        assert!((f32_at(&bytes, start + 24) - 25.0).abs() < 1e-5);
        assert_eq!(bytes[start + 28], PAINT_GRADIENT);
        assert_eq!(bytes[start + 29], 1);
        assert_eq!(bytes[start + 30], 0);
        assert!((f32_at(&bytes, start + 54) - 100.0).abs() < 1e-5);
        let mut repeat = Ksc0Sink::new(200, 100, false);
        repeat.draw_radial_gradient_repeating(
            rect(0.0, 0.0, 200.0, 100.0),
            [100.0, 50.0],
            [100.0, 50.0],
            &[],
        );
        let repeat_bytes = repeat.finish().to_vec();
        assert_eq!(repeat_bytes[start + 30], 1);
    }

    #[test]
    fn q3_translate_only_used_for_exact_representable_values() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.push_transform([1.0, 0.0, 0.0, 1.0, 1.5, -2.25]);
        sink.fill_rect(rect(0.0, 0.0, 10.0, 10.0), Rgba8::WHITE);
        sink.pop_transform();
        let exact = sink.buf[HEADER_SIZE + 5 + 2];
        assert_eq!(exact, TXFORM_TRANSLATE_Q3);
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.push_transform([1.0, 0.0, 0.0, 1.0, 0.1, 0.2]);
        sink.fill_rect(rect(0.0, 0.0, 10.0, 10.0), Rgba8::WHITE);
        sink.pop_transform();
        let inexact = sink.buf[HEADER_SIZE + 5 + 2];
        assert_eq!(inexact, TXFORM_TRANSLATE_F32);
    }

    #[test]
    fn resource_table_round_trips_image_and_font_entries() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.fill_rect(rect(0.0, 0.0, 10.0, 10.0), Rgba8::WHITE);
        sink.register_image_resource(42, 2, 3, 0, &[1, 2, 3, 4]);
        sink.register_font_resource(7, 11, 22, 1, 1000);
        let bytes = sink.finish().to_vec();
        let offset = u32_at(&bytes, 28) as usize;
        assert_ne!(offset, 0);
        assert!(offset > HEADER_SIZE && offset < bytes.len());
        let count = u32_at(&bytes, offset) as usize;
        assert_eq!(count, 2);
        let mut pos = offset + 4;
        let hash = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let width = u32_at(&bytes, pos);
        pos += 4;
        let height = u32_at(&bytes, pos);
        pos += 4;
        let kind = bytes[pos];
        pos += 1;
        let format = bytes[pos];
        pos += 1;
        pos += 2;
        let len = u32_at(&bytes, pos) as usize;
        pos += 4;
        assert_eq!(
            (hash, width, height, kind, format, len),
            (7, 0, 1000, RES_KIND_FONT_METADATA, 0, 20)
        );
        pos += len;
        let hash2 = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let width2 = u32_at(&bytes, pos);
        pos += 4;
        let height2 = u32_at(&bytes, pos);
        pos += 4;
        let kind2 = bytes[pos];
        pos += 1;
        let format2 = bytes[pos];
        pos += 1;
        pos += 2;
        let len2 = u32_at(&bytes, pos) as usize;
        pos += 4;
        assert_eq!(
            (hash2, width2, height2, kind2, format2, len2),
            (42, 2, 3, RES_KIND_IMAGE, 0, 4)
        );
        assert_eq!(&bytes[pos..pos + 4], &[1, 2, 3, 4]);
    }

    #[test]
    fn fx_hash_matches_engine_font_key_formula() {
        fn reference(bytes: &[u8]) -> u64 {
            const SEED: u64 = 0xcbf29ce484222325;
            const K: u64 = 0x100000001b3;
            let mut h = SEED;
            let mut i = 0;
            while i + 8 <= bytes.len() {
                let word = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
                h = (h.rotate_left(5) ^ word).wrapping_mul(K);
                i += 8;
            }
            for &byte in &bytes[i..] {
                h = (h ^ u64::from(byte)).wrapping_mul(K);
            }
            h ^ (bytes.len() as u64)
        }
        assert_eq!(fx_hash_u64(b"test"), reference(b"test"));
        assert_eq!(fx_hash_u64(b""), reference(b""));
        assert_eq!(fx_hash_u64(&[7u8; 33]), reference(&[7u8; 33]));
    }

    #[test]
    fn reset_reuses_buffer_capacity() {
        let mut sink = Ksc0Sink::new(100, 100, true);
        sink.fill_rect(rect(0.0, 0.0, 50.0, 50.0), Rgba8::BLACK);
        let cap = sink.buf.capacity();
        sink.reset(320, 240, false);
        assert_eq!(sink.buf.capacity(), cap);
        assert_eq!(sink.op_count(), 0);
    }

    #[test]
    fn used_ids_record_images_and_glyph_runs_sorted() {
        let mut sink = Ksc0Sink::new(200, 100, false);
        sink.draw_image_ref(rect(0.0, 0.0, 10.0, 10.0), 42);
        sink.draw_image_ref(rect(0.0, 0.0, 10.0, 10.0), 7);
        let glyphs = [PaintGlyph {
            glyph_id: 1,
            x: 0.0,
            y: 10.0,
            source_start: 0,
            source_end: 1,
        }];
        for font_id in [3, 1] {
            sink.draw_glyph_run(PaintGlyphRun {
                font_id,
                font_size_px: 16.0,
                color: Rgba8::BLACK,
                baseline_y: 10.0,
                is_vertical: false,
                glyphs: &glyphs,
            });
        }
        assert_eq!(sink.used_image_hashes(), vec![7, 42]);
        assert_eq!(sink.used_font_ids(), vec![1, 3]);
        assert_eq!(sink.take_used_images(), vec![7, 42]);
        assert!(sink.used_image_hashes().is_empty());
        assert_eq!(sink.take_used_fonts(), vec![1, 3]);
        assert!(sink.used_font_ids().is_empty());
    }

    #[test]
    fn reset_clears_used_resource_sets() {
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.draw_image_ref(rect(0.0, 0.0, 10.0, 10.0), 9);
        sink.reset(100, 100, false);
        assert!(sink.used_image_hashes().is_empty());
        assert!(sink.used_font_ids().is_empty());
    }

    #[test]
    fn form_control_text_tracks_font_only_when_registered() {
        let mut plain = Ksc0Sink::new(200, 100, false);
        plain.draw_form_control_text(rect(10.0, 20.0, 100.0, 20.0), "hello", Rgba8::BLACK);
        assert!(plain.used_font_ids().is_empty());

        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../engine/public/fonts/Arimo.ttf"
        );
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let mut sink = Ksc0Sink::new(200, 100, false);
        sink.set_form_control_font(3, bytes, 0);
        sink.draw_form_control_text(rect(10.0, 20.0, 100.0, 20.0), "hello", Rgba8::BLACK);
        assert_eq!(sink.used_font_ids(), vec![3]);
    }

    #[test]
    fn resource_registration_deduplicates_by_kind_and_hash() {
        let hint = [2u32.to_le_bytes(), 3u32.to_le_bytes()].concat();
        let mut sink = Ksc0Sink::new(100, 100, false);
        for _ in 0..2 {
            sink.register_image_resource(42, 2, 3, IMAGE_FORMAT_ENCODED, &hint);
            sink.register_font_resource(7, 11, 22, 1, 1000);
        }
        let bytes = sink.finish().to_vec();
        let offset = u32_at(&bytes, 28) as usize;
        assert_eq!(u32_at(&bytes, offset), 2);
    }

    #[test]
    fn format_two_image_resource_writes_hint_payload() {
        let hint = [2u32.to_le_bytes(), 3u32.to_le_bytes()].concat();
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.register_image_resource(42, 2, 3, IMAGE_FORMAT_ENCODED, &hint);
        let bytes = sink.finish().to_vec();
        let offset = u32_at(&bytes, 28) as usize;
        assert_eq!(u32_at(&bytes, offset), 1);
        let mut pos = offset + 4;
        let hash = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let width = u32_at(&bytes, pos);
        pos += 4;
        let height = u32_at(&bytes, pos);
        pos += 4;
        let kind = bytes[pos];
        pos += 1;
        let format = bytes[pos];
        pos += 1;
        pos += 2;
        let len = u32_at(&bytes, pos) as usize;
        pos += 4;
        assert_eq!(
            (hash, width, height, kind, format, len),
            (42, 2, 3, RES_KIND_IMAGE, IMAGE_FORMAT_ENCODED, 8)
        );
        assert_eq!(&bytes[pos..pos + 8], &hint);
    }

    #[test]
    fn font_metadata_entry_and_key_formula_match_core() {
        let blob_hash = fx_hash_u64(b"sfnt");
        let stable = stable_font_hash(blob_hash);
        let mut sink = Ksc0Sink::new(100, 100, false);
        sink.register_font_resource(7, stable, blob_hash, 1, 2048);
        let bytes = sink.finish().to_vec();
        let offset = u32_at(&bytes, 28) as usize;
        assert_eq!(u32_at(&bytes, offset), 1);
        let mut pos = offset + 4;
        let hash = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let width = u32_at(&bytes, pos);
        pos += 4;
        let height = u32_at(&bytes, pos);
        pos += 4;
        let kind = bytes[pos];
        pos += 1;
        let format = bytes[pos];
        pos += 1;
        pos += 2;
        let len = u32_at(&bytes, pos) as usize;
        pos += 4;
        assert_eq!(
            (hash, width, height, kind, format, len),
            (7, 0, 2048, RES_KIND_FONT_METADATA, 0, 20)
        );
        let stable_out = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
        let blob_out = u64::from_le_bytes(bytes[pos + 8..pos + 16].try_into().unwrap());
        let face = u32_at(&bytes, pos + 16);
        assert_eq!((stable_out, blob_out, face), (stable, blob_hash, 1));
        let mut expected_stable = blob_hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        expected_stable ^= expected_stable >> 27;
        let expected_stable = expected_stable.wrapping_mul(0x94D0_49BB_1331_11EB);
        assert_eq!(stable_font_hash(blob_hash), expected_stable);
        assert_eq!(font_data_key(blob_hash, 1), mix64(blob_hash, 1));
    }
}
