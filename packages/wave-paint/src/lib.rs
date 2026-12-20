// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Direct display-list painting and KSC0/PDF sink interfaces for Kitesurf.

pub mod backgrounds_text;
pub mod borders_shadows;
pub mod effects_replaced;
pub mod ksc0_sink;
pub mod stacking;

use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;

/// Premultiplied-independent 8-bit RGBA color.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rgba8(pub [u8; 4]);

impl Rgba8 {
    pub const TRANSPARENT: Self = Self([0, 0, 0, 0]);
    pub const BLACK: Self = Self([0, 0, 0, 255]);
    pub const WHITE: Self = Self([255, 255, 255, 255]);

    /// Construct an RGBA8 color from channel bytes.
    #[inline]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([r, g, b, a])
    }

    /// Multiply alpha by `opacity` in `[0.0, 1.0]`.
    #[inline]
    pub fn with_opacity(self, opacity: f32) -> Self {
        let a = (f32::from(self.0[3]) * opacity.clamp(0.0, 1.0)).round() as u8;
        Self([self.0[0], self.0[1], self.0[2], a])
    }

    /// Whether the color is fully transparent.
    #[inline]
    pub const fn is_transparent(self) -> bool {
        self.0[3] == 0
    }
}

/// Semantic part marker emitted alongside paint ops for hit-testing and inspection.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum PaintPartKind {
    Background = 0,
    Border = 1,
    Text = 2,
    Image = 3,
    Svg = 4,
    FormControl = 5,
    Canvas = 6,
}

/// Clip geometry pushed onto a [`PaintSink`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipShape {
    Rect(PhysicalRect),
    RoundedRect { rect: PhysicalRect, radii: [f32; 4] },
}

/// CSS compositing blend mode for isolated layers.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BlendModeKind {
    #[default]
    Normal = 0,
    Multiply = 1,
    Screen = 2,
    Overlay = 3,
    Darken = 4,
    Lighten = 5,
    Difference = 6,
    Exclusion = 7,
}

/// Filter primitive applied to an isolated layer or backdrop-filter root.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilterOp {
    GaussianBlur(f32),
    ColorMatrix([f32; 20]),
    DropShadow {
        dx: f32,
        dy: f32,
        blur: f32,
        color: Rgba8,
    },
}

/// Single positioned glyph emitted to a [`PaintSink`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintGlyph {
    pub glyph_id: u32,
    pub x: f32,
    pub y: f32,
    pub source_start: u32,
    pub source_end: u32,
}

/// Glyph run payload emitted to a [`PaintSink`].
#[derive(Clone, Debug, PartialEq)]
pub struct PaintGlyphRun<'a> {
    pub font_id: u32,
    pub font_size_px: f32,
    pub color: Rgba8,
    pub baseline_y: f32,
    pub is_vertical: bool,
    pub glyphs: &'a [PaintGlyph],
}

/// Box-shadow draw parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxShadowParams {
    pub rect: PhysicalRect,
    pub radii: [f32; 4],
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur_radius: f32,
    pub spread_radius: f32,
    pub color: Rgba8,
    pub inset: bool,
}

/// Gradient stop in sRGB space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    pub offset: f32,
    pub color: Rgba8,
}

/// Direct paint sink bypassing `anyrender` translation layers.
pub trait PaintSink {
    fn push_transform(&mut self, matrix: [f64; 6]);
    fn pop_transform(&mut self);
    fn push_clip(&mut self, clip: ClipShape);
    fn pop_clip(&mut self);
    fn push_opacity(&mut self, alpha: f32);
    fn pop_opacity(&mut self);
    fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, clip: Option<ClipShape>) {
        let _ = (blend, clip);
        self.push_opacity(alpha);
    }
    fn pop_layer(&mut self) {
        self.pop_opacity();
    }
    fn push_backdrop_filter(&mut self, clip: ClipShape, filters: &[FilterOp]) {
        let _ = filters;
        self.push_clip(clip);
    }
    fn pop_backdrop_filter(&mut self) {
        self.pop_clip();
    }
    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8);
    fn fill_rounded_rect(&mut self, rect: PhysicalRect, radii: [f32; 4], color: Rgba8) {
        let _ = radii;
        self.fill_rect(rect, color);
    }
    fn stroke_rect(&mut self, rect: PhysicalRect, width: f32, color: Rgba8) {
        let _ = (rect, width, color);
    }
    fn fill_path(&mut self, path: &kurbo::BezPath, color: Rgba8) {
        let _ = (path, color);
    }
    fn draw_box_shadow(&mut self, shadow: BoxShadowParams) {
        let _ = shadow;
    }
    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        let _ = run;
    }
    fn draw_linear_gradient(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
    ) {
        let _ = (rect, start, end, stops);
    }
    fn draw_image_ref(&mut self, rect: PhysicalRect, image_hash: u64) {
        let _ = (rect, image_hash);
    }
    fn begin_part(&mut self, node: NodeId, part: PaintPartKind);
    fn end_part(&mut self);
}

/// No-op sink for layout/paint benchmarks and testing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NullSink;

impl NullSink {
    pub fn new() -> Self {
        Self
    }
}

impl PaintSink for NullSink {
    fn push_transform(&mut self, _matrix: [f64; 6]) {}
    fn pop_transform(&mut self) {}
    fn push_clip(&mut self, _clip: ClipShape) {}
    fn pop_clip(&mut self) {}
    fn push_opacity(&mut self, _alpha: f32) {}
    fn pop_opacity(&mut self) {}
    fn fill_rect(&mut self, _rect: PhysicalRect, _color: Rgba8) {}
    fn begin_part(&mut self, _node: NodeId, _part: PaintPartKind) {}
    fn end_part(&mut self) {}
}

/// Top-level paint coordinator over a laid-out `FragmentTree`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayListBuilder {
    pub max_layers: u32,
    glyph_scratch: Vec<PaintGlyph>,
}

impl DisplayListBuilder {
    /// Create a display list builder with the default layer cap.
    pub fn new() -> Self {
        Self {
            max_layers: 128,
            glyph_scratch: Vec::new(),
        }
    }

    /// Paint a laid-out `FragmentTree` into `sink` in CSS Appendix E stacking order.
    pub fn paint_document<S: PaintSink>(
        &mut self,
        doc: &wave_dom::Document,
        fragments: &wave_layout::fragment::FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
    ) -> stacking::StackingPlan {
        let plan = stacking::build_stacking_plan(fragments, scroll, viewport_clip);
        self.glyph_scratch.clear();
        for entry in &plan.entries {
            let Some(frag) = fragments.get(entry.fragment_id) else {
                continue;
            };
            let bounds = PhysicalRect {
                x: entry.abs_origin.x,
                y: entry.abs_origin.y,
                width: frag.border_rect.width,
                height: frag.border_rect.height,
            };
            let style = frag.node_id.and_then(|nid| doc.computed_style(nid));
            let clip = entry.clip_rect.unwrap_or(viewport_clip);
            let pushed_clip = entry.clip_rect.is_some();
            if let Some(c) = entry.clip_rect {
                sink.push_clip(ClipShape::Rect(c));
            }
            paint_fragment_entry(
                sink,
                fragments,
                frag,
                entry,
                bounds,
                clip,
                style.as_deref(),
                &mut self.glyph_scratch,
            );
            if pushed_clip {
                sink.pop_clip();
            }
        }
        plan
    }

    /// Release transient paint scratch state.
    pub fn release_scratch(&mut self) {
        self.glyph_scratch = Vec::new();
    }
}

fn stylo_color_to_rgba8(
    color: &style::values::computed::Color,
    current_color: &style::color::AbsoluteColor,
) -> Rgba8 {
    let abs = color.resolve_to_absolute(current_color);
    let srgb = abs.to_color_space(style::color::ColorSpace::Srgb);
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgba8::new(
        to_u8(srgb.components.0),
        to_u8(srgb.components.1),
        to_u8(srgb.components.2),
        to_u8(srgb.alpha),
    )
}

fn stylo_border_style(
    kind: style::values::specified::BorderStyle,
) -> borders_shadows::BorderStyleKind {
    use style::values::specified::BorderStyle;
    match kind {
        BorderStyle::None | BorderStyle::Hidden => borders_shadows::BorderStyleKind::None,
        BorderStyle::Solid => borders_shadows::BorderStyleKind::Solid,
        BorderStyle::Double => borders_shadows::BorderStyleKind::Double,
        BorderStyle::Dotted => borders_shadows::BorderStyleKind::Dotted,
        BorderStyle::Dashed => borders_shadows::BorderStyleKind::Dashed,
        BorderStyle::Groove => borders_shadows::BorderStyleKind::Groove,
        BorderStyle::Ridge => borders_shadows::BorderStyleKind::Ridge,
        BorderStyle::Inset => borders_shadows::BorderStyleKind::Inset,
        BorderStyle::Outset => borders_shadows::BorderStyleKind::Outset,
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_fragment_entry<S: PaintSink>(
    sink: &mut S,
    fragments: &wave_layout::fragment::FragmentTree,
    frag: &wave_layout::fragment::Fragment,
    entry: &stacking::PaintEntry,
    bounds: PhysicalRect,
    clip: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    glyph_scratch: &mut Vec<PaintGlyph>,
) {
    let opacity = style
        .map_or(1.0, |s| s.get_effects().opacity)
        .clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let current = style.map(|s| s.get_inherited_text().color);
    let text_color = current.as_ref().map_or(Rgba8::BLACK, |c| {
        stylo_color_to_rgba8(&style::values::computed::Color::currentcolor(), c)
    });
    if let Some(cv) = style {
        let cur = cv.get_inherited_text().color;
        let bg = stylo_color_to_rgba8(&cv.get_background().background_color, &cur);
        if !bg.is_transparent() {
            let layer = backgrounds_text::BackgroundLayer::Solid(bg.with_opacity(opacity));
            backgrounds_text::paint_backgrounds(
                sink,
                frag.node_id,
                bounds,
                [0.0; 4],
                clip,
                &[layer],
            );
        }
        let b = cv.get_border();
        let border_spec = borders_shadows::BorderSpec {
            widths: frag.border(fragments),
            colors: [
                stylo_color_to_rgba8(&b.border_top_color, &cur).with_opacity(opacity),
                stylo_color_to_rgba8(&b.border_right_color, &cur).with_opacity(opacity),
                stylo_color_to_rgba8(&b.border_bottom_color, &cur).with_opacity(opacity),
                stylo_color_to_rgba8(&b.border_left_color, &cur).with_opacity(opacity),
            ],
            styles: [
                stylo_border_style(b.border_top_style),
                stylo_border_style(b.border_right_style),
                stylo_border_style(b.border_bottom_style),
                stylo_border_style(b.border_left_style),
            ],
            radii: [0.0; 4],
            corner_shape: borders_shadows::CornerShape::Round,
        };
        borders_shadows::paint_borders(sink, bounds, &border_spec);
    }
    if !fragments.lines_for(frag).is_empty() {
        backgrounds_text::paint_line_boxes(
            sink,
            fragments,
            frag,
            entry.abs_origin,
            text_color,
            opacity,
            None,
            glyph_scratch,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{ClipShape, DisplayListBuilder, NullSink, PaintPartKind, PaintSink, Rgba8};
    use crate::ksc0_sink::{Ksc0Sink, WIRE_VERSION};
    use wave_dom::{Document, NodeId};
    use wave_layout::geometry::PhysicalRect;
    use wave_layout::LayoutEngine;
    use wave_text::TextContext;

    #[test]
    fn null_sink_and_builder_accept_paint_calls() {
        let mut builder = DisplayListBuilder::new();
        let mut sink = NullSink::new();
        let rect = PhysicalRect {
            x: 1.0,
            y: 2.0,
            width: 30.0,
            height: 40.0,
        };
        let node = NodeId::from_index(0).expect("zero index fits in NodeId");
        sink.push_transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        sink.push_clip(ClipShape::Rect(rect));
        sink.push_opacity(0.5);
        sink.begin_part(node, PaintPartKind::Background);
        sink.fill_rect(rect, Rgba8::WHITE.with_opacity(0.5));
        sink.end_part();
        sink.pop_opacity();
        sink.pop_clip();
        sink.pop_transform();
        builder.release_scratch();
        assert_eq!(builder.max_layers, 128);
    }

    #[test]
    fn end_to_end_html_paints_valid_ksc0_v19_scene() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>\
             body { margin: 0; background: #ffffff; }\
             #box { width: 120px; height: 40px; background: #ff3366; border: 2px solid #112233; color: #000000; }\
             </style></head><body><div id='box'>Hello KSC0</div></body></html>",
        );
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);

        let viewport = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };
        let mut builder = DisplayListBuilder::new();
        let mut sink = Ksc0Sink::new(800, 600, true);
        let plan = builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport,
            &mut sink,
        );
        let bytes = sink.finish();
        assert!(!plan.entries.is_empty());
        assert_eq!(&bytes[0..4], b"KSC0");
        assert_eq!(
            u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            WIRE_VERSION
        );
        assert!(
            bytes.len() > 28,
            "expected encoded paint commands, got {} bytes",
            bytes.len()
        );
    }
}
