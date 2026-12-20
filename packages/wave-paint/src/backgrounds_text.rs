// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Viewport-clipped backgrounds, line-box text, and form control painting.

use crate::{ClipShape, GradientStop, PaintGlyph, PaintGlyphRun, PaintPartKind, PaintSink, Rgba8};
use wave_dom::NodeId;
use wave_layout::fragment::{Fragment, FragmentTree, LineBox, LineItem};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};

/// Hard per-axis tile cap for repeating background images.
pub const MAX_TILES_PER_AXIS: usize = 512;

const BORDER_WIDTH: f32 = 1.0;
const CONTROL_INSET: f32 = 0.25;
const DEFAULT_THICKNESS: f32 = 1.0;

/// One background layer painted inside an element border box.
#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum BackgroundLayer {
    Solid(Rgba8),
    LinearGradient { angle_deg: f32, stops: Vec<GradientStop> },
    TiledImage { image_hash: u64, tile_size: PhysicalSize, repeat_x: bool, repeat_y: bool },
}

/// Bit flags for CSS text decoration lines.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextDecorationFlags;

impl TextDecorationFlags {
    pub const UNDERLINE: u8 = 0x01;
    pub const OVERLINE: u8 = 0x02;
    pub const LINE_THROUGH: u8 = 0x04;
}

/// Resolved text decoration style applied to a text run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextDecorationSpec {
    pub flags: u8,
    pub color: Rgba8,
    pub thickness: f32,
}

/// Semantic form control appearance and text payload.
#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum FormControlPaintSpec {
    TextField { text: String, placeholder: String, is_placeholder: bool, accent: Rgba8 },
    Checkbox { checked: bool, accent: Rgba8 },
    Radio { checked: bool, accent: Rgba8 },
    Range { fraction: f32, accent: Rgba8 },
    Select { label: String, accent: Rgba8 },
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

fn positive_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

/// Paint clipped background layers for `node`.
pub fn paint_backgrounds<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    radii: [f32; 4],
    viewport_clip: PhysicalRect,
    layers: &[BackgroundLayer],
) {
    if let Some(node) = node {
        sink.begin_part(node, PaintPartKind::Background);
    }
    let x0 = border_rect.x.max(viewport_clip.x);
    let y0 = border_rect.y.max(viewport_clip.y);
    let x1 = (border_rect.x + border_rect.width).min(viewport_clip.x + viewport_clip.width);
    let y1 = (border_rect.y + border_rect.height).min(viewport_clip.y + viewport_clip.height);
    let visible = rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0));
    if visible.width > 0.0 && visible.height > 0.0 {
        for layer in layers {
            match layer {
                BackgroundLayer::Solid(color) => sink.fill_rounded_rect(border_rect, radii, *color),
                BackgroundLayer::LinearGradient { angle_deg, stops } => {
                    let (start, end) = linear_gradient_endpoints(border_rect, *angle_deg);
                    sink.draw_linear_gradient(border_rect, start, end, stops);
                }
                BackgroundLayer::TiledImage {
                    image_hash,
                    tile_size,
                    repeat_x,
                    repeat_y,
                } => {
                    let repeat = [*repeat_x, *repeat_y];
                    paint_tiled_image(sink, border_rect, visible, *image_hash, *tile_size, repeat);
                }
            }
        }
    }
    if node.is_some() {
        sink.end_part();
    }
}

fn paint_tiled_image<S: PaintSink>(
    sink: &mut S,
    border: PhysicalRect,
    visible: PhysicalRect,
    image_hash: u64,
    tile: PhysicalSize,
    repeat: [bool; 2],
) {
    let (vx0, vx1) = (visible.x, visible.x + visible.width);
    let (vy0, vy1) = (visible.y, visible.y + visible.height);
    let cols = tile_axis_range(border.x, tile.width, vx0, vx1, repeat[0]);
    let rows = tile_axis_range(border.y, tile.height, vy0, vy1, repeat[1]);
    let (Some((col_start, col_count)), Some((row_start, row_count))) = (cols, rows) else {
        return;
    };
    sink.push_clip(ClipShape::Rect(visible));
    for column in 0..col_count {
        let x = border.x + (col_start + column) as f32 * tile.width;
        for row in 0..row_count {
            let y = border.y + (row_start + row) as f32 * tile.height;
            sink.draw_image_ref(rect(x, y, tile.width, tile.height), image_hash);
        }
    }
    sink.pop_clip();
}

fn tile_axis_range(
    origin: f32,
    tile: f32,
    start: f32,
    end: f32,
    repeat: bool,
) -> Option<(u32, u32)> {
    let finite = origin.is_finite() && tile.is_finite() && start.is_finite() && end.is_finite();
    if !finite || tile <= 0.0 || end <= start {
        return None;
    }
    if !repeat {
        return (origin + tile > start && origin < end).then_some((0, 1));
    }
    let start_f = ((start - origin) / tile).floor().max(0.0);
    if !start_f.is_finite() || start_f >= u32::MAX as f32 {
        return None;
    }
    let first = origin + start_f as u32 as f32 * tile;
    if first >= end {
        return None;
    }
    let count = ((end - first) / tile).ceil();
    let count = count.clamp(1.0, MAX_TILES_PER_AXIS as f32);
    Some((start_f as u32, count as u32))
}

fn linear_gradient_endpoints(rect: PhysicalRect, angle_deg: f32) -> ([f32; 2], [f32; 2]) {
    let angle = if angle_deg.is_finite() {
        angle_deg
    } else {
        180.0
    };
    let (sin, cos) = angle.to_radians().sin_cos();
    let width = rect.width.max(0.0);
    let height = rect.height.max(0.0);
    let half = 0.5 * (width * sin.abs() + height * cos.abs());
    let (cx, cy) = (rect.x + width * 0.5, rect.y + height * 0.5);
    let (dx, dy) = (sin * half, -cos * half);
    ([cx - dx, cy - dy], [cx + dx, cy + dy])
}

/// Paint line-box text, inline decorations, and text decorations for `frag`.
pub fn paint_line_boxes<S: PaintSink>(
    sink: &mut S,
    tree: &FragmentTree,
    frag: &Fragment,
    abs_origin: PhysicalPoint,
    text_color: Rgba8,
    opacity: f32,
    decoration: Option<TextDecorationSpec>,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    for line in tree.lines_for(frag) {
        for item in tree.line_items(line) {
            match item {
                LineItem::InlineBoxDecoration {
                    rect: local,
                    margin_offset_x,
                    opacity: item_opacity,
                    ..
                } => {
                    let alpha = (item_opacity * opacity).clamp(0.0, 1.0);
                    let pushed = alpha < 1.0;
                    if pushed {
                        sink.push_opacity(alpha);
                    }
                    let x = abs_origin.x + local.x + margin_offset_x;
                    let target = rect(x, abs_origin.y + local.y, local.width, local.height);
                    sink.fill_rect(target, decoration.map_or(text_color, |s| s.color));
                    if pushed {
                        sink.pop_opacity();
                    }
                }
                LineItem::TextRun { .. } => {
                    let style = TextRunPaintStyle {
                        abs_origin,
                        text_color,
                        opacity,
                        decoration,
                    };
                    paint_text_run(sink, tree, line, item, style);
                }
                LineItem::AtomicBox { .. } => {}
            }
        }
    }
}

struct TextRunPaintStyle {
    abs_origin: PhysicalPoint,
    text_color: Rgba8,
    opacity: f32,
    decoration: Option<TextDecorationSpec>,
}

fn paint_text_run<S: PaintSink>(
    sink: &mut S,
    tree: &FragmentTree,
    line: &LineBox,
    item: &LineItem,
    style: TextRunPaintStyle,
) {
    let TextRunPaintStyle {
        abs_origin,
        text_color,
        opacity,
        decoration,
    } = style;
    let LineItem::TextRun {
        node_id,
        font_id,
        font_size_px,
        glyph_start,
        glyph_len,
        source_end,
        x,
        width,
        is_rtl,
        is_vertical,
        ..
    } = item
    else {
        return;
    };
    let start = *glyph_start as usize;
    let end = start.saturating_add(*glyph_len as usize);
    let source = tree.glyphs().get(start..end).unwrap_or(&[]);
    let (bx, by) = (abs_origin.x + *x, abs_origin.y + line.baseline);
    let vert = *is_vertical;
    let se = *source_end;
    let mut glyphs = Vec::with_capacity(source.len());
    let mut pen = 0.0;
    let mut prev = None;
    for (i, glyph) in source.iter().enumerate() {
        let cluster = glyph.cluster;
        let next = source.get(i + 1).map(|g| g.cluster);
        let next = if *is_rtl { prev } else { next };
        let end = next
            .map_or(se, |c| if c > cluster { c } else { se })
            .max(cluster);
        let (ox, oy) = if vert { (pen, 0.0) } else { (bx + pen, by) };
        glyphs.push(PaintGlyph {
            glyph_id: glyph.glyph_id,
            x: ox + glyph.x_offset,
            y: oy + glyph.y_offset,
            source_start: cluster,
            source_end: end,
        });
        let adv = (glyph.x_advance, glyph.y_advance);
        pen += if vert { adv.1 } else { adv.0 };
        prev = Some(cluster);
    }
    if vert {
        sink.push_transform([0.0, 1.0, -1.0, 0.0, f64::from(bx), f64::from(by)]);
    }
    if let Some(node) = node_id {
        sink.begin_part(*node, PaintPartKind::Text);
    }
    sink.draw_glyph_run(PaintGlyphRun {
        font_id: *font_id,
        font_size_px: *font_size_px,
        color: text_color.with_opacity(opacity),
        baseline_y: by,
        is_vertical: vert,
        glyphs: &glyphs,
    });
    if node_id.is_some() {
        sink.end_part();
    }
    if vert {
        sink.pop_transform();
    }
    if let Some(spec) = decoration {
        let thickness = positive_or(spec.thickness, DEFAULT_THICKNESS);
        let color = spec.color.with_opacity(opacity);
        let size = positive_or(*font_size_px, 0.0);
        let lines = [
            (TextDecorationFlags::UNDERLINE, 0.1),
            (TextDecorationFlags::OVERLINE, -0.8),
            (TextDecorationFlags::LINE_THROUGH, -0.3),
        ];
        let w = width.max(0.0);
        for (flag, ratio) in lines {
            if spec.flags & flag == 0 {
                continue;
            }
            let offset = size * ratio;
            let line_rect = if vert {
                rect(bx - offset - thickness, by, thickness, w)
            } else {
                rect(bx, by + offset, w, thickness)
            };
            sink.fill_rect(line_rect, color);
        }
    }
}

/// Paint a semantic form control inside `control`.
pub fn paint_form_control<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    control: PhysicalRect,
    spec: &FormControlPaintSpec,
) {
    if let Some(node) = node {
        sink.begin_part(node, PaintPartKind::FormControl);
    }
    match spec {
        FormControlPaintSpec::TextField { accent, .. } => paint_control_box(sink, control, *accent),
        FormControlPaintSpec::Checkbox { checked, accent } => {
            paint_control_box(sink, control, *accent);
            if *checked {
                sink.fill_rect(inset_rect(control), *accent);
            }
        }
        FormControlPaintSpec::Radio { checked, accent } => {
            let radius = control.width.min(control.height).max(0.0) * 0.5;
            sink.fill_rounded_rect(control, [radius; 4], Rgba8::WHITE);
            sink.stroke_rect(control, BORDER_WIDTH, *accent);
            if *checked {
                let inner = inset_rect(control);
                let inner_radius = inner.width.min(inner.height).max(0.0) * 0.5;
                sink.fill_rounded_rect(inner, [inner_radius; 4], *accent);
            }
        }
        FormControlPaintSpec::Range { fraction, accent } => {
            let fraction = positive_or(*fraction, 0.0).clamp(0.0, 1.0);
            let height = (control.height * 0.25)
                .max(1.0)
                .min(control.height.max(0.0));
            let y = control.y + (control.height - height) * 0.5;
            sink.fill_rect(rect(control.x, y, control.width, height), *accent);
            let thumb = control.height.min(control.width).max(0.0);
            let x = control.x + fraction * (control.width - thumb).max(0.0);
            sink.fill_rect(rect(x, control.y, thumb, thumb), *accent);
        }
        FormControlPaintSpec::Select { accent, .. } => {
            paint_control_box(sink, control, *accent);
            let height = control.height.max(0.0);
            let chevron_h = height * 0.25;
            let pad = height * 0.25;
            let max_width = (control.width - pad * 2.0).max(0.0);
            let chevron_w = (height * 0.5).min(max_width);
            let x = control.x + control.width - pad - chevron_w;
            let y = control.y + (control.height - chevron_h) * 0.5;
            sink.fill_rect(rect(x, y, chevron_w, chevron_h), *accent);
        }
    }
    if node.is_some() {
        sink.end_part();
    }
}

fn paint_control_box<S: PaintSink>(sink: &mut S, control: PhysicalRect, accent: Rgba8) {
    sink.fill_rect(control, Rgba8::WHITE);
    sink.stroke_rect(control, BORDER_WIDTH, accent);
}

fn inset_rect(control: PhysicalRect) -> PhysicalRect {
    let inset = control.width.min(control.height).max(0.0) * CONTROL_INSET;
    rect(
        control.x + inset,
        control.y + inset,
        (control.width - inset * 2.0).max(0.0),
        (control.height - inset * 2.0).max(0.0),
    )
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::{linear_gradient_endpoints, paint_backgrounds, paint_form_control, paint_line_boxes, rect};
    use super::{BackgroundLayer, FormControlPaintSpec, TextDecorationFlags, TextDecorationSpec, MAX_TILES_PER_AXIS};
    use crate::{ClipShape, PaintGlyph, PaintGlyphRun, PaintPartKind, PaintSink, Rgba8}; use wave_dom::NodeId;
    use wave_layout::fragment::{Fragment, FragmentPayload, FragmentTree, LineBox, LineItem};
    use wave_layout::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize}; use wave_layout::BoxId;
    use wave_text::shape::ShapedGlyph;

    type GlyphRun = (Rgba8, f32, bool, Vec<PaintGlyph>);

    #[derive(Default)]
    struct RecordingSink {
        fills: Vec<(PhysicalRect, Rgba8)>, images: Vec<(PhysicalRect, u64)>,
        transforms: Vec<[f64; 6]>, opacities: Vec<f32>,
        parts: Vec<PaintPartKind>, glyph_runs: Vec<GlyphRun>,
    }

    impl PaintSink for RecordingSink {
        fn push_transform(&mut self, m: [f64; 6]) { self.transforms.push(m); }
        fn pop_transform(&mut self) {}
        fn push_clip(&mut self, _: ClipShape) {} fn pop_clip(&mut self) {}
        fn push_opacity(&mut self, a: f32) { self.opacities.push(a); } fn pop_opacity(&mut self) {}
        fn fill_rect(&mut self, r: PhysicalRect, c: Rgba8) { self.fills.push((r, c)); }
        fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) { self.glyph_runs.push((run.color, run.baseline_y, run.is_vertical, run.glyphs.to_vec())); }
        fn draw_image_ref(&mut self, r: PhysicalRect, h: u64) { self.images.push((r, h)); }
        fn begin_part(&mut self, _: NodeId, p: PaintPartKind) { self.parts.push(p); } fn end_part(&mut self) {}
    }

    fn node(i: u32) -> NodeId { NodeId::from_index(i).expect("node id") }
    fn assert_close(a: f32, e: f32) { assert!((a - e).abs() < 1e-3, "expected {e}, got {a}"); }
    fn assert_rect_close(a: PhysicalRect, e: PhysicalRect) {
        assert_close(a.x, e.x); assert_close(a.y, e.y); assert_close(a.width, e.width); assert_close(a.height, e.height);
    }
    fn fragment(payload: FragmentPayload) -> Fragment {
        Fragment {
            box_id: BoxId::from_index(0).expect("box id"), node_id: None, border_rect: PhysicalRect::default(),
            padding: Default::default(), border: Default::default(), margin: Default::default(),
            ink_overflow: PhysicalRect::default(), scroll_overflow: PhysicalSize::default(),
            first_baseline: None, last_baseline: None, first_child: None, last_child: None, next_sibling: None,
            parent: None, z_index: None, is_stacking_context: false, is_positioned: false, is_float: false,
            clips_overflow: false, payload,
        }
    }
    fn glyph(id: u32, cluster: u32) -> ShapedGlyph { ShapedGlyph { glyph_id: id, cluster, ..Default::default() } }
    fn line(tree: &mut FragmentTree, baseline: f32, items: &[LineItem]) -> LineBox {
        let (item_start, item_len) = tree.push_line_items(items);
        LineBox { baseline, item_start, item_len, ..Default::default() }
    }
    fn text_run(n: u32, gs: u32, gl: u32, se: u32, vert: bool) -> LineItem {
        LineItem::TextRun { node_id: Some(node(n)), font_id: 4, font_size_px: 16.0, glyph_start: gs, glyph_len: gl,
            source_start: 0, source_end: se, x: 5.0, y: 0.0, width: 15.0, is_rtl: false, is_vertical: vert }
    }
    fn paint_control(n: u32, control: PhysicalRect, spec: &FormControlPaintSpec) -> RecordingSink {
        let mut sink = RecordingSink::default(); paint_form_control(&mut sink, Some(node(n)), control, spec); sink
    }

    #[test]
    fn tiled_background_skips_offscreen_tiles_and_caps_count() {
        let tiled = |image_hash, size| BackgroundLayer::TiledImage {
            image_hash, tile_size: PhysicalSize { width: size, height: size },
            repeat_x: true, repeat_y: true,
        };
        let mut sink = RecordingSink::default();
        let border = rect(0.0, 0.0, 1000.0, 1000.0);
        paint_backgrounds(&mut sink, Some(node(0)), border, [0.0; 4], rect(500.0, 500.0, 20.0, 20.0), &[tiled(7, 10.0)]);
        assert_eq!(sink.parts, [PaintPartKind::Background]);
        assert_eq!(sink.images.len(), 4);
        for (tile, hash) in &sink.images {
            assert_eq!(*hash, 7);
            assert!(tile.x >= 500.0 && tile.x < 520.0);
            assert!(tile.y >= 500.0 && tile.y < 520.0);
        }
        let mut capped = RecordingSink::default();
        let wide = rect(0.0, 0.0, 2048.0, 2.0);
        paint_backgrounds(&mut capped, Some(node(0)), wide, [0.0; 4], wide, &[tiled(9, 1.0)]);
        assert_eq!(capped.images.len(), MAX_TILES_PER_AXIS * 2);
    }

    #[test]
    fn linear_gradient_endpoints_follow_css_angles() {
        let box_rect = rect(10.0, 20.0, 100.0, 50.0);
        let cases = [
            (0.0, [60.0, 70.0], [60.0, 20.0]),
            (90.0, [10.0, 45.0], [110.0, 45.0]),
            (180.0, [60.0, 20.0], [60.0, 70.0]),
        ];
        for (angle, start_expected, end_expected) in cases {
            let (start, end) = linear_gradient_endpoints(box_rect, angle);
            assert_close(start[0], start_expected[0]); assert_close(start[1], start_expected[1]);
            assert_close(end[0], end_expected[0]); assert_close(end[1], end_expected[1]);
        }
    }

    #[test]
    fn paint_line_boxes_emits_glyphs_decorations_and_vertical_transform() {
        let mut tree = FragmentTree::new();
        let first = ShapedGlyph { x_advance: 8.0, x_offset: 0.5, y_offset: -0.5, ..glyph(5, 0) };
        let second = ShapedGlyph { x_advance: 7.0, ..glyph(6, 1) };
        let (glyph_start, glyph_len) = tree.push_glyphs(&[first, second]);
        let vertical = ShapedGlyph { y_advance: 10.0, ..glyph(9, 0) };
        let (vertical_start, vertical_len) = tree.push_glyphs(&[vertical]);
        let lines = [
            line(&mut tree, 12.0, &[
                LineItem::InlineBoxDecoration {
                    node_id: Some(node(2)), rect: rect(2.0, 3.0, 10.0, 4.0),
                    margin_offset_x: 1.5, opacity: 0.5,
                },
                text_run(3, glyph_start, glyph_len, 2, false),
            ]),
            line(&mut tree, 12.0, &[text_run(1, vertical_start, vertical_len, 4, true)]),
        ];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let spec = TextDecorationSpec { flags: TextDecorationFlags::UNDERLINE | TextDecorationFlags::LINE_THROUGH,
            color: Rgba8::new(255, 0, 0, 255), thickness: 2.0 };
        let mut sink = RecordingSink::default();
        paint_line_boxes(&mut sink, &tree, &frag, PhysicalPoint { x: 100.0, y: 200.0 }, Rgba8::new(10, 20, 30, 255), 0.5, Some(spec));
        assert_eq!(sink.parts, [PaintPartKind::Text, PaintPartKind::Text]);
        assert_eq!(sink.opacities, [0.25]);
        assert_rect_close(sink.fills[0].0, rect(103.5, 203.0, 10.0, 4.0));
        assert_eq!(sink.fills[0].1, spec.color);
        let (color, baseline_y, _, glyphs) = &sink.glyph_runs[0];
        assert_eq!(*color, Rgba8::new(10, 20, 30, 128)); assert_close(*baseline_y, 212.0);
        assert_close(glyphs[0].x, 105.5); assert_close(glyphs[0].y, 211.5);
        assert_eq!((glyphs[0].source_start, glyphs[0].source_end), (0, 1));
        assert_close(glyphs[1].x, 113.0); assert_close(glyphs[1].y, 212.0);
        assert_eq!((glyphs[1].source_start, glyphs[1].source_end), (1, 2));
        assert_rect_close(sink.fills[1].0, rect(105.0, 213.6, 15.0, 2.0));
        assert_eq!(sink.fills[1].1, spec.color.with_opacity(0.5));
        assert_rect_close(sink.fills[2].0, rect(105.0, 207.2, 15.0, 2.0));
        assert_eq!(sink.transforms, [[0.0, 1.0, -1.0, 0.0, 105.0, 212.0]]); assert!(sink.glyph_runs[1].2);
    }

    #[test]
    fn form_controls_mark_parts_and_emit_expected_rects() {
        let accent = Rgba8::new(1, 2, 3, 255);
        let range_spec = FormControlPaintSpec::Range { fraction: 0.5, accent };
        let range = paint_control(0, rect(0.0, 0.0, 100.0, 20.0), &range_spec);
        assert_eq!(range.parts, [PaintPartKind::FormControl]);
        assert_rect_close(range.fills[0].0, rect(0.0, 7.5, 100.0, 5.0));
        assert_rect_close(range.fills[1].0, rect(40.0, 0.0, 20.0, 20.0)); assert_eq!(range.fills[1].1, accent);
        let check_spec = FormControlPaintSpec::Checkbox { checked: true, accent };
        let checkbox = paint_control(1, rect(10.0, 10.0, 16.0, 16.0), &check_spec);
        assert_eq!(checkbox.parts, [PaintPartKind::FormControl]);
        assert_rect_close(checkbox.fills[1].0, rect(14.0, 14.0, 8.0, 8.0)); assert_eq!(checkbox.fills[1].1, accent);
        let select_spec = FormControlPaintSpec::Select { label: "Choice".to_owned(), accent };
        let select = paint_control(2, rect(0.0, 0.0, 120.0, 21.0), &select_spec);
        assert_eq!(select.parts, [PaintPartKind::FormControl]);
        assert_rect_close(select.fills[1].0, rect(104.25, 7.875, 10.5, 5.25)); assert_eq!(select.fills[1].1, accent);
    }
}
