// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Direct display-list painting and KSC0/PDF sink interfaces.

pub mod backgrounds_text;
pub mod border_image;
pub mod borders_shadows;
pub mod box_styles;
pub mod effects_replaced;
pub mod fieldset;
mod reference_filter;
pub mod sand_style;
mod selected_text;
pub mod stacking;
pub mod style_extract;
mod text_field;

use std::hash::{Hash, Hasher};

use crate::box_styles::{BoxStyles, PseudoBox};
use wave_dom::element::{FormControlState, ReplacedData};
use wave_dom::{Document, NodeId};
use wave_layout::box_tree::PseudoSource;
use wave_layout::fragment::FragmentTree;
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use wave_layout::view::{LayoutView, Piece, Rounded};
use style::values::computed::BackgroundClip;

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
    TextDecoration = 7,
    Checkbox { checked: bool } = 8,
    Radio { checked: bool } = 9,
    Outline = 10,
    TableBorder = 11,
    TableRowBackground = 12,
    Marker = 13,
    Iframe = 14,
}

/// Clip geometry pushed onto a [`PaintSink`].
#[derive(Clone, Debug, PartialEq)]
pub enum ClipShape {
    Rect(PhysicalRect),
    RoundedRect {
        rect: PhysicalRect,
        radii: [f32; 4],
    },
    RoundedRectElliptical {
        rect: PhysicalRect,
        radii: [borders_shadows::CornerRadius; 4],
    },
    Path(kurbo::BezPath),
    EvenOddPath(kurbo::BezPath),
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
    ColorDodge = 8,
    ColorBurn = 9,
    HardLight = 10,
    SoftLight = 11,
    Hue = 12,
    Saturation = 13,
    Color = 14,
    Luminosity = 15,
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

/// Font styling hints applied to the glyph runs painted inside a text run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphRunStyle {
    pub weight: f32,
    pub italic: bool,
    pub synthetic_oblique: bool,
}

impl Default for GlyphRunStyle {
    fn default() -> Self {
        Self {
            weight: 400.0,
            italic: false,
            synthetic_oblique: false,
        }
    }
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
    pub radii_xy: Option<[f32; 8]>,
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

/// Color space a gradient interpolates its stops in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GradientSpace {
    #[default]
    Srgb,
    LinearSrgb,
    Lab,
    Lch,
    Hsl,
    Hwb,
    Oklab,
    Oklch,
    DisplayP3,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    XyzD50,
    XyzD65,
}

/// Decoded image resource supplied by the host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageResource {
    pub image_hash: u64,
    pub natural_width: f32,
    pub natural_height: f32,
    pub object_fit: Option<effects_replaced::ObjectFit>,
}

/// One draw command for an inline SVG replaced element.
#[derive(Clone, Debug, PartialEq)]
pub enum SvgPaintCommand {
    FillPath {
        path: kurbo::BezPath,
        color: Rgba8,
    },
    StrokePath {
        path: kurbo::BezPath,
        width: f32,
        color: Rgba8,
    },
}

/// Decoded inline SVG draw commands.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgResource {
    pub commands: Vec<SvgPaintCommand>,
    pub natural_width: f32,
    pub natural_height: f32,
}

/// Decoded canvas bitmap reference.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasResource {
    pub image_hash: u64,
}

/// Host-supplied replaced-element resource.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplacedResource {
    Image(ImageResource),
    Svg(SvgResource),
    Canvas(CanvasResource),
    Iframe { image_hash: u64 },
}

/// Host callbacks for decoded images, inline SVG, canvas bitmaps, and backgrounds.
pub trait PaintResourceProvider {
    fn replaced(&self, _node: NodeId) -> Option<ReplacedResource> {
        None
    }

    /// Return `(image_hash, natural_width, natural_height)` for a background URL.
    fn background_image(&self, _node: NodeId, _url: &str) -> Option<(u64, f32, f32)> {
        None
    }

    /// Return `(image_hash, natural_width, natural_height)` for a `content: url()` box.
    fn content_image(&self, _box_id: wave_layout::BoxId) -> Option<(u64, f32, f32)> {
        None
    }

    /// True when the first available font of `_families` needs a synthetic oblique for the
    /// requested font style. Takes no node, because a pseudo-element can name its own fonts.
    fn synthetic_oblique(
        &self,
        _families: &[wave_layout::style_extract::FontFamilyEntry],
        _weight: f32,
        _style: wave_text::fonts::FontStyle,
        _stretch: f32,
    ) -> bool {
        false
    }

    /// Rounded ascent and descent of a run's font, as layout uses them.
    fn rounded_font_metrics(&self, _font_id: u32, _font_size_px: f32) -> Option<(f32, f32)> {
        None
    }

    /// Ink bounds of every glyph of a face in pixels relative to its origin, or `None` when
    /// unknown.
    fn font_ink_bounds(&self, _font_id: u32, _font_size_px: f32) -> Option<[f32; 4]> {
        None
    }

    /// Pseudo-element that generated `box_id` or the pseudo box around it, whose style paints
    /// text without a DOM node; `None` for a box that belongs to an element.
    fn generating_pseudo(&self, _box_id: wave_layout::BoxId) -> Option<PseudoSource> {
        None
    }

    /// Pseudo-element whose own box is `box_id`, so that the box paints with its style. Unlike
    /// `generating_pseudo`, `None` for the text inside that box and for bare generated text.
    fn pseudo_box(&self, _box_id: wave_layout::BoxId) -> Option<PseudoSource> {
        None
    }
}

/// Direct paint sink bypassing `anyrender` translation layers.
pub trait PaintSink {
    fn push_transform(&mut self, matrix: [f64; 6]);
    fn pop_transform(&mut self);
    fn push_clip(&mut self, clip: ClipShape);
    fn pop_clip(&mut self);
    fn push_mask_layer(&mut self, clip: ClipShape) {
        self.push_clip(clip);
    }
    fn pop_mask_layer(&mut self) {
        self.pop_clip();
    }
    fn push_isolation_layer(&mut self) {
        self.push_layer(BlendModeKind::Normal, 1.0, None);
    }
    fn push_opacity(&mut self, alpha: f32);
    fn pop_opacity(&mut self);
    fn push_layer_filter(&mut self, filters: &[FilterOp]) {
        let _ = filters;
    }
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
    fn set_viewport_scroll(&mut self, scroll_x: f32, scroll_y: f32) {
        let _ = (scroll_x, scroll_y);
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
    fn stroke_path(&mut self, path: &kurbo::BezPath, width: f32, color: Rgba8) {
        let _ = (path, width, color);
    }
    fn draw_box_shadow(&mut self, shadow: BoxShadowParams) {
        let _ = shadow;
    }
    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        let _ = run;
    }
    fn set_glyph_run_style(&mut self, _style: Option<GlyphRunStyle>) {}
    fn set_gradient_space(&mut self, _space: GradientSpace) {}
    fn draw_linear_gradient(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
    ) {
        let _ = (start, end);
        if let Some(stop) = stops.first() {
            self.fill_rect(rect, stop.color);
        }
    }
    fn draw_radial_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
    ) {
        let _ = (center, radii);
        if let Some(stop) = stops.first() {
            self.fill_rect(rect, stop.color);
        }
    }
    fn draw_conic_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
    ) {
        let _ = (center, angle_deg);
        if let Some(stop) = stops.first() {
            self.fill_rect(rect, stop.color);
        }
    }
    fn draw_linear_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.draw_linear_gradient(rect, start, end, stops);
    }
    fn draw_radial_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.draw_radial_gradient(rect, center, radii, stops);
    }
    fn draw_conic_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
    ) {
        self.draw_conic_gradient(rect, center, angle_deg, stops);
    }
    fn draw_image_ref(&mut self, rect: PhysicalRect, image_hash: u64) {
        let _ = (rect, image_hash);
    }
    /// How many drawing steps one tile of the image takes, at least 1.
    fn image_steps(&mut self, image_hash: u64) -> usize {
        let _ = image_hash;
        1
    }
    /// Fill `area` with `image_hash` drawn into `tile` and repeated on that tile's grid.
    /// Return false when the sink cannot repeat an image in one draw, so the caller draws tiles.
    fn fill_image_repeat(
        &mut self,
        area: PhysicalRect,
        tile: PhysicalRect,
        image_hash: u64,
    ) -> bool {
        let _ = (area, tile, image_hash);
        false
    }
    /// Rasterize one tile of a gradient that `draw` paints into `tile`, and register it under a
    /// content hash. Return that hash, or None when the sink cannot rasterize tiles.
    fn rasterize_gradient_tile<F>(&mut self, tile: PhysicalRect, draw: &mut F) -> Option<u64>
    where
        Self: Sized,
        F: FnMut(&mut Self, PhysicalRect, f32, f32),
    {
        let _ = (tile, draw);
        None
    }
    fn draw_svg_node(&mut self, _node: NodeId, _rect: PhysicalRect) -> bool {
        false
    }
    fn draw_canvas_node(&mut self, _node: NodeId, _rect: PhysicalRect) -> bool {
        false
    }
    fn draw_iframe_node(&mut self, _node: NodeId, _rect: PhysicalRect) -> bool {
        false
    }
    fn draw_image_node(&mut self, _node: NodeId, _rect: PhysicalRect, _src: &str) -> bool {
        false
    }
    /// Whether bounds in the current transform cannot show in the sink's frame.
    fn bounds_outside(&self, _bounds: PhysicalRect) -> bool {
        false
    }
    /// Whether the sink writes the text of runs, as a PDF does. Finding it means collapsing the
    /// white space of a whole node, which no picture needs.
    fn wants_text_run_hint(&self) -> bool {
        false
    }
    /// Whether a line outside the bounds is left out even if its glyphs may reach into them, as on
    /// a printed page, where each line is on one page only.
    fn omits_lines_outside(&self) -> bool {
        false
    }
    /// The text that the source offsets of the next run count in.
    /// It is the text of a node with its white space collapsed.
    fn begin_text_run_hint(&mut self, _text: &str) {}
    fn end_text_run_hint(&mut self) {}
    /// How far the baseline of a control's label sits below the middle of its line, when the font
    /// of the current part is known.
    fn form_text_baseline_shift(&self, _text: &str, _font_size: f32) -> Option<f32> {
        None
    }

    fn draw_form_control_text(&mut self, rect: PhysicalRect, text: &str, color: Rgba8) {
        let _ = (rect, text, color);
    }
    fn begin_part(&mut self, node: NodeId, part: PaintPartKind);
    fn end_part(&mut self);
    /// Group what a pseudo-element of `origin` paints, which is no part of `origin` itself.
    /// `mask` is the pseudo's own; without one, the mask that `origin` is under applies.
    fn begin_pseudo(&mut self, origin: NodeId, mask: Option<effects_replaced::MaskSpec>) {
        let _ = (origin, mask);
    }
    fn end_pseudo(&mut self) {}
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

/// Retained glyph scratch capacity above this glyph count is released after a paint.
const PAINT_SCRATCH_KEEP: usize = 1024;

/// Top-level paint coordinator over a laid-out `LayoutView`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayListBuilder {
    omit_background: bool,
    glyph_scratch: Vec<PaintGlyph>,
    line_scratch: backgrounds_text::LineScratch,
    frames: Vec<ActiveFrame>,
    plan: stacking::StackingPlan,
}

impl DisplayListBuilder {
    /// Create a display list builder with the default settings.
    pub fn new() -> Self {
        Self {
            omit_background: false,
            glyph_scratch: Vec::new(),
            line_scratch: backgrounds_text::LineScratch::default(),
            frames: Vec::new(),
            plan: stacking::StackingPlan::default(),
        }
    }

    /// Skip the fallback opaque white viewport fill painted before canvas backgrounds.
    pub fn set_omit_background(&mut self, omit: bool) {
        self.omit_background = omit;
    }

    /// Paint a laid-out `FragmentTree` into `sink` in CSS Appendix E stacking order.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_document<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
    ) -> &stacking::StackingPlan {
        self.paint_document_inner(doc, fragments, scroll, viewport_clip, sink, None, None)
    }

    /// Paint with host-supplied resources for replaced elements and backgrounds.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn paint_document_with_resources<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
    ) -> &stacking::StackingPlan {
        self.paint_document_inner(doc, fragments, scroll, viewport_clip, sink, resources, None)
    }

    /// Paint with host-supplied resources, reusing style facts kept across the pages of a print.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_document_with_resources_cached<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
        cache: &mut stacking::PlanStyleCache,
    ) -> &stacking::StackingPlan {
        self.paint_document_inner(
            doc,
            fragments,
            scroll,
            viewport_clip,
            sink,
            resources,
            Some(cache),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn paint_document_inner<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
        cache: Option<&mut stacking::PlanStyleCache>,
    ) -> &stacking::StackingPlan {
        let view = LayoutView::for_paint(fragments);
        let styles = BoxStyles::new(doc, resources);
        let clip_radii = |piece: Piece| -> [borders_shadows::CornerRadius; 4] {
            let radii = view.border_box(piece).and_then(|Rounded(border)| {
                styles.with_style(view, piece, |cv| {
                    style_extract::padding_clip_elliptical_radii(cv, border)
                })
            });
            radii.unwrap_or([borders_shadows::CornerRadius::ZERO; 4])
        };
        let root_scroll = view.root_piece().map_or(PhysicalPoint::default(), |root| {
            view.scroll_offset_in(scroll, root)
        });
        let mut plan = std::mem::take(&mut self.plan);
        stacking::build_stacking_plan_into(
            &mut plan,
            view,
            scroll,
            viewport_clip,
            Some(styles),
            &clip_radii,
            cache,
        );
        sink.set_viewport_scroll(root_scroll.x, root_scroll.y);
        if !self.omit_background {
            sink.fill_rect(viewport_clip, Rgba8::WHITE);
        }
        let mut canvas = canvas_background(doc, view, viewport_clip, root_scroll, resources);
        let propagated_node = canvas.as_ref().map(|(node, _)| *node);
        let html_fragment =
            element_child(doc, doc.root(), "html").and_then(|html| view.own_pieces(html).next());
        let canvas_entry = html_fragment.and_then(|fragment| {
            plan.scope_markers
                .iter()
                .find_map(|marker| match marker.kind {
                    stacking::ScopeMarkerKind::BeginEffectScope {
                        piece,
                        node_id: None,
                        ..
                    } if piece == fragment => Some(marker.entry_index as usize),
                    _ => None,
                })
        });
        let paint_canvas =
            |sink: &mut S,
             canvas: &mut Option<(NodeId, Vec<backgrounds_text::BackgroundLayer>)>| {
                let Some((node, layers)) = canvas.take() else {
                    return;
                };
                if !layers.is_empty() {
                    backgrounds_text::paint_backgrounds(
                        sink,
                        Some(node),
                        viewport_clip,
                        [borders_shadows::CornerRadius::ZERO; 4],
                        viewport_clip,
                        &layers,
                    );
                }
            };
        let mut canvas_painted = false;
        if canvas_entry.is_none() {
            paint_canvas(sink, &mut canvas);
            canvas_painted = true;
        }
        self.glyph_scratch.clear();
        let selection = selected_text::SelectedTexts::of(doc);
        self.frames.clear();
        let frames = &mut self.frames;
        let mut suppressed_depth: u32 = 0;
        let mut marker_index = 0usize;
        for (index, entry) in plan.entries.iter().enumerate() {
            while marker_index < plan.scope_markers.len()
                && plan.scope_markers[marker_index].entry_index as usize <= index
            {
                apply_scope_marker(
                    plan.scope_markers[marker_index],
                    styles,
                    view,
                    sink,
                    &mut *frames,
                    &mut suppressed_depth,
                );
                marker_index += 1;
            }
            if !canvas_painted && canvas_entry == Some(index) {
                canvas_painted = true;
                if suppressed_depth == 0 {
                    paint_canvas(sink, &mut canvas);
                }
            }
            if suppressed_depth > 0 {
                continue;
            }
            let piece = entry.piece;
            let Some(Rounded(border)) = view.border_box(piece) else {
                continue;
            };
            let pseudo = styles.pseudo(view, piece);
            let element_style = if pseudo.is_none() {
                view.node(piece).and_then(|nid| doc.computed_style(nid))
            } else {
                None
            };
            let style = match &pseudo {
                Some(pseudo) => Some(&*pseudo.style),
                None => element_style.as_deref(),
            };
            let bounds = PhysicalRect {
                x: entry.abs_origin.x,
                y: entry.abs_origin.y,
                width: border.width,
                height: border.height,
            };
            let mut clip = entry.clip_rect.unwrap_or(viewport_clip);
            if entry.transformed {
                let x0 = clip.x.min(bounds.x);
                let y0 = clip.y.min(bounds.y);
                let x1 = (clip.x + clip.width).max(bounds.x + bounds.width);
                let y1 = (clip.y + clip.height).max(bounds.y + bounds.height);
                clip = PhysicalRect {
                    x: x0,
                    y: y0,
                    width: (x1 - x0).max(0.0),
                    height: (y1 - y0).max(0.0),
                };
            }
            if let Some(pseudo) = &pseudo {
                let mask = pseudo_mask(pseudo, view, piece, bounds, resources);
                sink.begin_pseudo(pseudo.origin, mask);
            }
            paint_fragment_entry(
                sink,
                doc,
                view,
                piece,
                entry,
                clip,
                scroll,
                style,
                pseudo.as_ref().map(|pseudo| pseudo.origin),
                propagated_node,
                resources,
                selection.as_ref(),
                &mut self.glyph_scratch,
                &mut self.line_scratch,
            );
            if pseudo.is_some() {
                sink.end_pseudo();
            }
        }
        while marker_index < plan.scope_markers.len() {
            apply_scope_marker(
                plan.scope_markers[marker_index],
                styles,
                view,
                sink,
                &mut *frames,
                &mut suppressed_depth,
            );
            marker_index += 1;
        }
        if !canvas_painted {
            paint_canvas(sink, &mut canvas);
        }
        debug_assert!(frames.is_empty());
        self.trim_scratch();
        self.plan = plan;
        &self.plan
    }

    /// Release transient paint scratch state.
    pub fn release_scratch(&mut self) {
        self.glyph_scratch = Vec::new();
        self.line_scratch = backgrounds_text::LineScratch::default();
    }

    fn trim_scratch(&mut self) {
        if self.glyph_scratch.capacity() > PAINT_SCRATCH_KEEP {
            self.glyph_scratch = Vec::new();
        } else {
            self.glyph_scratch.clear();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActiveFrame {
    EffectApplied(effects_replaced::ActiveEffectGuard),
    EffectSuppressed,
    Clip,
}

fn clip_shape_for_radii(
    rect: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
) -> ClipShape {
    if radii.iter().all(|radius| radius.is_zero()) {
        return ClipShape::Rect(rect);
    }
    if radii
        .iter()
        .all(|radius| (radius.rx - radius.ry).abs() <= f32::EPSILON)
    {
        return ClipShape::RoundedRect {
            rect,
            radii: radii.map(|radius| radius.rx.max(0.0)),
        };
    }
    ClipShape::RoundedRectElliptical { rect, radii }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn apply_scope_marker<S: PaintSink>(
    marker: stacking::ScopeMarker,
    styles: BoxStyles<'_>,
    view: LayoutView,
    sink: &mut S,
    frames: &mut Vec<ActiveFrame>,
    suppressed_depth: &mut u32,
) {
    match marker.kind {
        stacking::ScopeMarkerKind::BeginEffectScope {
            piece,
            abs_origin,
            node_id,
            border_rect,
        } => {
            if *suppressed_depth > 0 {
                frames.push(ActiveFrame::EffectSuppressed);
                *suppressed_depth += 1;
                return;
            }
            match begin_effect_scope(styles, view, piece, abs_origin, node_id, border_rect, sink) {
                Some(guard) => frames.push(ActiveFrame::EffectApplied(guard)),
                None => {
                    frames.push(ActiveFrame::EffectSuppressed);
                    *suppressed_depth += 1;
                }
            }
        }
        stacking::ScopeMarkerKind::EndEffectScope { .. } => match frames.pop() {
            Some(ActiveFrame::EffectApplied(guard)) => {
                effects_replaced::pop_effects(sink, guard);
            }
            Some(ActiveFrame::EffectSuppressed) => {
                *suppressed_depth = suppressed_depth.saturating_sub(1);
            }
            Some(ActiveFrame::Clip) | None => {}
        },
        stacking::ScopeMarkerKind::BeginClip { rect, radii, .. } => {
            sink.push_clip(clip_shape_for_radii(rect, radii));
            frames.push(ActiveFrame::Clip);
        }
        stacking::ScopeMarkerKind::EndClip { .. } => {
            if matches!(frames.pop(), Some(ActiveFrame::Clip)) {
                sink.pop_clip();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn begin_effect_scope<S: PaintSink>(
    styles: BoxStyles<'_>,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
    node_override: Option<NodeId>,
    border_rect_override: Option<PhysicalRect>,
    sink: &mut S,
) -> Option<effects_replaced::ActiveEffectGuard> {
    if !view.contains(piece) {
        return Some(effects_replaced::ActiveEffectGuard::default());
    }
    let node = view.node(piece);
    let doc = styles.doc;
    let foreign_anchor = node_override.is_some() && node != node_override;
    let has_transform =
        border_rect_override.is_none() && !foreign_anchor && view.transform(piece).is_some();
    let push = |cv: &style::properties::ComputedValues| {
        if !style_has_effects(cv, has_transform) {
            return Some(effects_replaced::ActiveEffectGuard::default());
        }
        let mut spec = match border_rect_override {
            Some(rect) => style_extract::extract_effect_spec_with_border_rect(cv, doc, rect),
            None => style_extract::extract_effect_spec(cv, doc, view, piece, abs_origin),
        };
        if foreign_anchor {
            spec.transform = None;
        }
        // The root element has no backdrop to filter, and a backdrop layer here would clip
        // the canvas background, which paints inside this scope, to the root's border box.
        let node = node_override.or(node);
        if !spec.backdrop_filters.is_empty()
            && node.and_then(|node| doc.links(node)?.parent) == Some(doc.root())
        {
            spec.backdrop_filters.clear();
        }
        let singular = spec
            .transform
            .is_some_and(style_extract::transform_is_singular);
        if spec.opacity <= 0.0 || singular {
            None
        } else {
            Some(effects_replaced::push_effects(sink, &spec))
        }
    };
    let pushed = match node_override {
        Some(node) => doc.with_computed_style(node, push),
        None => styles.with_style(view, piece, push),
    };
    pushed.unwrap_or(Some(effects_replaced::ActiveEffectGuard::default()))
}

fn style_has_effects(cv: &style::properties::ComputedValues, has_transform: bool) -> bool {
    use style::values::computed::basic_shape::ClipPath;
    use style::values::computed::{Blend, Isolation};
    use style::values::specified::box_::WillChangeBits;
    if has_transform {
        return true;
    }
    let effects = cv.get_effects();
    effects.opacity < 1.0
        || effects.mix_blend_mode != Blend::Normal
        || !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
        || !matches!(cv.get_svg().clip_path, ClipPath::None)
        || matches!(cv.get_box().isolation, Isolation::Isolate)
        || cv
            .get_box()
            .will_change
            .bits
            .intersects(WillChangeBits::BACKDROP_ROOT)
}

/// The mask of a pseudo-element's own box. The sink finds an element's mask by its node, which
/// this box does not have.
fn pseudo_mask(
    pseudo: &PseudoBox,
    view: LayoutView,
    piece: Piece,
    bounds: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<effects_replaced::MaskSpec> {
    if !effects_replaced::has_mask_image(&pseudo.style) {
        return None;
    }
    let origin = PhysicalPoint {
        x: bounds.x,
        y: bounds.y,
    };
    let Rounded(border_rect) = view.border_box(piece)?;
    let Rounded(padding_rect) = view.padding_box(piece)?;
    let Rounded(content_rect) = view.content_box(piece)?;
    let edges = view.edges(piece)?;
    effects_replaced::extract_mask_spec(
        &pseudo.style,
        Some(pseudo.origin),
        bounds,
        local_to_abs(padding_rect, border_rect, origin),
        local_to_abs(content_rect, border_rect, origin),
        style_extract::border_radii(&pseudo.style, bounds),
        edges.border,
        edges.padding,
        resources,
    )
}

fn element_child(doc: &Document, parent: NodeId, name: &str) -> Option<NodeId> {
    let mut child = doc.links(parent).and_then(|links| links.first_child());
    while let Some(id) = child {
        if let Some(el) = doc.element(id) {
            let local: &str = doc.tag_name(el);
            if el.ns().is_html() && local.eq_ignore_ascii_case(name) {
                return Some(id);
            }
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    None
}

/// A rectangle from its origin and size.
pub(crate) fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

pub(crate) fn shift_rect(rect: PhysicalRect, dx: f32, dy: f32) -> PhysicalRect {
    PhysicalRect {
        x: rect.x + dx,
        y: rect.y + dy,
        width: rect.width,
        height: rect.height,
    }
}

fn clear_layer_clip(layer: &mut backgrounds_text::BackgroundLayer) {
    match layer {
        backgrounds_text::BackgroundLayer::Solid { clip, .. }
        | backgrounds_text::BackgroundLayer::LinearGradient { clip, .. }
        | backgrounds_text::BackgroundLayer::RadialGradient { clip, .. }
        | backgrounds_text::BackgroundLayer::ConicGradient { clip, .. }
        | backgrounds_text::BackgroundLayer::TiledImage { clip, .. } => *clip = None,
    }
}

struct CanvasPositionBox {
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
}

fn canvas_position_box(
    doc: &Document,
    view: LayoutView,
    html: NodeId,
    viewport_clip: PhysicalRect,
    root_scroll: PhysicalPoint,
) -> CanvasPositionBox {
    let fallback = shift_rect(viewport_clip, -root_scroll.x, -root_scroll.y);
    let empty = |rect: PhysicalRect| CanvasPositionBox {
        border_rect: rect,
        padding_rect: rect,
        content_rect: rect,
        radii: [borders_shadows::CornerRadius::ZERO; 4],
        border: PhysicalEdges::default(),
        padding: PhysicalEdges::default(),
    };
    let Some(html_piece) = view.own_pieces(html).next() else {
        return empty(fallback);
    };
    let Some(Rounded(html_border)) = view.border_box(html_piece) else {
        return empty(fallback);
    };
    let root_piece = view.root_piece();
    let root_rect = root_piece
        .and_then(|root| view.border_box(root))
        .map_or((0.0, 0.0), |Rounded(root)| (root.x, root.y));
    let origin = if Some(html_piece) == root_piece {
        PhysicalPoint {
            x: root_rect.0 - root_scroll.x,
            y: root_rect.1 - root_scroll.y,
        }
    } else {
        PhysicalPoint {
            x: root_rect.0 - root_scroll.x + html_border.x,
            y: root_rect.1 - root_scroll.y + html_border.y,
        }
    };
    let width = canvas_axis_size(doc, html, viewport_clip.width, html_border.width, true);
    let height = canvas_axis_size(doc, html, viewport_clip.height, html_border.height, false);
    let Some(edges) = view.edges(html_piece) else {
        return empty(fallback);
    };
    let (border, padding) = (edges.border, edges.padding);
    let border_rect = PhysicalRect {
        x: origin.x,
        y: origin.y,
        width,
        height,
    }
    .pixel_snapped();
    let padding_rect = PhysicalRect {
        x: border_rect.x + border.left,
        y: border_rect.y + border.top,
        width: (border_rect.width - border.left - border.right).max(0.0),
        height: (border_rect.height - border.top - border.bottom).max(0.0),
    };
    let content_rect = PhysicalRect {
        x: padding_rect.x + padding.left,
        y: padding_rect.y + padding.top,
        width: (padding_rect.width - padding.left - padding.right).max(0.0),
        height: (padding_rect.height - padding.top - padding.bottom).max(0.0),
    };
    let radii = doc
        .with_computed_style(html, |cv| style_extract::border_radii(cv, border_rect))
        .unwrap_or([borders_shadows::CornerRadius::ZERO; 4]);
    CanvasPositionBox {
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
    }
}

fn canvas_axis_size(
    doc: &Document,
    html: NodeId,
    viewport: f32,
    layout: f32,
    horizontal: bool,
) -> f32 {
    use style::values::computed::{Length, Size};
    let styled = doc
        .with_computed_style(html, |cv| {
            let position = cv.get_position();
            let size = if horizontal {
                &position.width
            } else {
                &position.height
            };
            match size {
                Size::LengthPercentage(lp) => {
                    let resolved = lp.0.resolve(Length::new(viewport.max(0.0))).px();
                    resolved.is_finite().then_some(resolved.max(0.0))
                }
                _ => None,
            }
        })
        .flatten();
    styled.unwrap_or(layout)
}

fn canvas_layers_for(
    doc: &Document,
    node: NodeId,
    position: &CanvasPositionBox,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<Vec<backgrounds_text::BackgroundLayer>> {
    doc.with_computed_style(node, |cv| {
        if !style_extract::has_background(cv) {
            return None;
        }
        let mut layers = style_extract::extract_background_layers_with_viewport(
            cv,
            Some(node),
            position.border_rect,
            position.padding_rect,
            position.content_rect,
            position.radii,
            position.border,
            position.padding,
            resources,
            Some(viewport_clip),
        );
        for layer in &mut layers {
            clear_layer_clip(layer);
        }
        Some(layers)
    })
    .flatten()
}

fn canvas_background(
    doc: &Document,
    view: LayoutView,
    viewport_clip: PhysicalRect,
    root_scroll: PhysicalPoint,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<(NodeId, Vec<backgrounds_text::BackgroundLayer>)> {
    let html = element_child(doc, doc.root(), "html")?;
    let body = element_child(doc, html, "body");
    let has_background = |node: NodeId| {
        doc.with_computed_style(node, style_extract::has_background)
            .unwrap_or(false)
    };
    if !has_background(html) && !body.is_some_and(has_background) {
        return None;
    }
    let position = canvas_position_box(doc, view, html, viewport_clip, root_scroll);
    if let Some(layers) = canvas_layers_for(doc, html, &position, viewport_clip, resources) {
        return Some((html, layers));
    }
    let body = body?;
    let layers = canvas_layers_for(doc, body, &position, viewport_clip, resources)?;
    Some((body, layers))
}

#[allow(clippy::too_many_arguments)]
fn column_rule_rect(
    content_abs: PhysicalRect,
    offset: f32,
    rule_width: f32,
    vertical: bool,
    reversed: bool,
) -> PhysicalRect {
    if vertical {
        let center = if reversed {
            content_abs.y + content_abs.height - offset
        } else {
            content_abs.y + offset
        };
        PhysicalRect {
            x: content_abs.x,
            y: center - rule_width * 0.5,
            width: content_abs.width,
            height: rule_width,
        }
    } else {
        let center = if reversed {
            content_abs.x + content_abs.width - offset
        } else {
            content_abs.x + offset
        };
        PhysicalRect {
            x: center - rule_width * 0.5,
            y: content_abs.y,
            width: rule_width,
            height: content_abs.height,
        }
    }
}

/// How far the content of a box has scrolled in it. The page's own scroll is applied elsewhere.
fn content_scroll(
    view: LayoutView,
    fragment: Piece,
    scroll: &wave_layout::query::ScrollState,
) -> PhysicalPoint {
    if view.clips_overflow(fragment) && view.root_piece() != Some(fragment) {
        view.scroll_offset_in(scroll, fragment)
    } else {
        PhysicalPoint::default()
    }
}

fn paint_fragment_entry<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    fragment: Piece,
    entry: &stacking::PaintEntry,
    viewport_clip: PhysicalRect,
    scroll: &wave_layout::query::ScrollState,
    style: Option<&style::properties::ComputedValues>,
    pseudo_origin: Option<NodeId>,
    propagated_node: Option<NodeId>,
    resources: Option<&dyn PaintResourceProvider>,
    selection: Option<&selected_text::SelectedTexts>,
    glyph_scratch: &mut Vec<PaintGlyph>,
    line_scratch: &mut backgrounds_text::LineScratch,
) {
    let node = view.node(fragment);
    let hidden = view.visibility_hidden(fragment)
        || style.is_some_and(|cv| {
            !matches!(
                cv.get_inherited_box().visibility,
                style::values::computed::Visibility::Visible
            )
        });
    if entry.phase == stacking::PaintPhase::ForegroundAndLines {
        if view.has_lines(fragment) || view.lines(fragment).next().is_some() {
            let text_color = style.map_or(Rgba8::BLACK, |cv| {
                style_extract::absolute_to_rgba8(&style_extract::current_color(cv))
            });
            let scrolled = content_scroll(view, fragment, scroll);
            let ctx = backgrounds_text::LinePaintContext {
                doc: Some(doc),
                frag_node: node,
                abs_origin: PhysicalPoint {
                    x: entry.abs_origin.x - scrolled.x,
                    y: entry.abs_origin.y - scrolled.y,
                },
                scrolled,
                text_color,
                opacity: 1.0,
                decoration: None,
                viewport_clip,
                provider: resources,
                fragment_hidden: hidden,
                inline_piece_totals: backgrounds_text::InlinePieceTotals::default(),
                selection,
            };
            backgrounds_text::paint_line_boxes_with_scratch(
                sink,
                view,
                fragment,
                &ctx,
                glyph_scratch,
                line_scratch,
            );
        }
        return;
    }
    if hidden {
        return;
    }
    let box_id = view.box_id(fragment);
    let Some(Rounded(border_rect)) = view.border_box(fragment) else {
        return;
    };
    let Some(edges) = view.edges(fragment) else {
        return;
    };
    let needs_same_box_child = view.is_sticky(fragment)
        || (view.is_table_part(fragment)
            && style.is_none_or(|cv| {
                matches!(
                    *cv.get_box().get_display(),
                    style::values::computed::Display::Table
                        | style::values::computed::Display::InlineTable
                )
            }));
    let grid_child_id = if needs_same_box_child
        && matches!(
            entry.phase,
            stacking::PaintPhase::BackgroundAndBorders
                | stacking::PaintPhase::Floats
                | stacking::PaintPhase::Positioned
        ) {
        box_id.and_then(|box_id| {
            view.children(fragment)
                .find(|&child| view.box_id(child) == Some(box_id) && view.node(child).is_none())
        })
    } else {
        None
    };
    let grid_child = grid_child_id.and_then(|child| {
        let Rounded(border) = view.border_box(child)?;
        let edges = view.edges(child)?;
        Some((child, border, edges))
    });
    let paint_origin = match grid_child {
        Some((_, border, _)) => PhysicalPoint {
            x: entry.abs_origin.x + border.x,
            y: entry.abs_origin.y + border.y,
        },
        None => entry.abs_origin,
    };
    let paint_border_rect = grid_child.map_or(border_rect, |(_, border, _)| border);
    let bounds = PhysicalRect {
        x: paint_origin.x,
        y: paint_origin.y,
        width: paint_border_rect.width,
        height: paint_border_rect.height,
    }
    .pixel_snapped();
    let border_widths = grid_child.map_or(edges.border, |(_, _, edges)| edges.border);
    let padding_widths = grid_child.map_or(edges.padding, |(_, _, edges)| edges.padding);
    let full_bounds = bounds;
    if entry.phase == stacking::PaintPhase::Outline {
        paint_outline_entry(sink, style, node, full_bounds);
        return;
    }
    let piece = fragment;
    let geometry_piece = grid_child.map_or(fragment, |(child, _, _)| child);
    let fieldset_paint = fieldset::fieldset_paint(doc, view, piece, full_bounds);
    let bounds = fieldset_paint
        .as_ref()
        .map_or(full_bounds, |paint| paint.bounds);
    let fieldset_gap = fieldset_paint.as_ref().map(|paint| paint.gap);
    let radii = style.map_or([borders_shadows::CornerRadius::ZERO; 4], |cv| {
        style_extract::border_radii(cv, bounds)
    });
    let suppress_empty_table = style.is_some_and(|cv| {
        let collapsed = matches!(
            *cv.get_box().get_display(),
            style::values::computed::Display::TableCell
        ) && has_collapsed_table_ancestor(view, doc, fragment);
        borders_shadows::should_suppress_empty_table_part(doc, view, piece, cv, collapsed)
    });
    let has_shadows =
        !suppress_empty_table && style.is_some_and(|cv| !cv.get_effects().box_shadow.0.is_empty());
    let shadows = if has_shadows {
        style.map_or_else(Vec::new, |cv| {
            style_extract::extract_box_shadows(cv, bounds, radii)
        })
    } else {
        Vec::new()
    };
    let (circular_radii, corner_shapes) = if has_shadows {
        (
            borders_shadows::shadow_radii(radii),
            style.map_or([borders_shadows::CornerShape::Round; 4], |cv| {
                style_extract::border_corner_shapes(cv)
            }),
        )
    } else {
        ([0.0; 4], [borders_shadows::CornerShape::Round; 4])
    };
    let is_canvas_source = node.is_some() && node == propagated_node;
    if shadows.iter().any(|shadow| !shadow.inset) {
        let outset_shadow_clip = if style.is_some_and(|cv| {
            !is_canvas_source
                && cv.get_effects().opacity >= 1.0
                && style_extract::background_covers_border_box(cv)
        }) && corner_shapes
            .iter()
            .all(|shape| *shape == borders_shadows::CornerShape::Round)
        {
            borders_shadows::OutsetShadowClip::Unclipped
        } else {
            borders_shadows::OutsetShadowClip::ToBorderShape
        };
        borders_shadows::paint_box_shadows(
            sink,
            bounds,
            circular_radii,
            corner_shapes,
            &shadows,
            Some(false),
            None,
            outset_shadow_clip,
        );
    }
    if let Some(cv) = style.filter(|cv| !suppress_empty_table && style_extract::has_background(cv))
    {
        if !is_canvas_source {
            let Some(Rounded(padding_local)) = view.padding_box(geometry_piece) else {
                return;
            };
            let Some(Rounded(content_local)) = view.content_box(geometry_piece) else {
                return;
            };
            let padding_abs = local_to_abs(padding_local, paint_border_rect, paint_origin);
            let content_abs = local_to_abs(content_local, paint_border_rect, paint_origin);
            let bg = cv.get_background();
            let plain_images = match &bg.background_image.0[..] {
                [] => true,
                [image] => matches!(image, style::values::computed::Image::None),
                _ => false,
            };
            let solid_clip = bg
                .background_clip
                .0
                .last()
                .copied()
                .unwrap_or(BackgroundClip::BorderBox);
            let is_table_part = matches!(
                *cv.get_box().get_display(),
                style::values::computed::Display::TableRow
                    | style::values::computed::Display::TableRowGroup
                    | style::values::computed::Display::TableHeaderGroup
                    | style::values::computed::Display::TableFooterGroup
            ) && matches!(
                cv.get_inherited_table().border_collapse,
                style::values::computed::BorderCollapse::Separate
            );
            if plain_images && !is_table_part && !matches!(solid_clip, BackgroundClip::Text) {
                if let Some(layer) = style_extract::solid_background_layer(
                    cv,
                    bounds,
                    padding_abs,
                    content_abs,
                    radii,
                    border_widths,
                    padding_widths,
                ) {
                    backgrounds_text::paint_backgrounds(
                        sink,
                        node,
                        bounds,
                        radii,
                        viewport_clip,
                        std::slice::from_ref(&layer),
                    );
                }
            } else {
                let layers = style_extract::extract_background_layers_with_viewport(
                    cv,
                    node.or(pseudo_origin),
                    bounds,
                    padding_abs,
                    content_abs,
                    radii,
                    border_widths,
                    padding_widths,
                    resources,
                    Some(viewport_clip),
                );
                if !layers.is_empty() {
                    paint_background_layers(
                        sink,
                        doc,
                        view,
                        piece,
                        node,
                        bounds,
                        radii,
                        viewport_clip,
                        &layers,
                        is_table_part,
                        paint_origin,
                    );
                }
            }
        }
    }
    if let Some(cv) = style {
        if matches!(
            entry.phase,
            stacking::PaintPhase::BackgroundAndBorders
                | stacking::PaintPhase::Floats
                | stacking::PaintPhase::Positioned
        ) && borders_shadows::is_table_style(cv)
        {
            if let Some(node) = node.filter(|node| Some(*node) != propagated_node) {
                let grid_piece = grid_child_id.unwrap_or(fragment);
                paint_table_column_backgrounds(
                    sink,
                    doc,
                    view,
                    node,
                    grid_piece,
                    paint_origin,
                    viewport_clip,
                    resources,
                );
            }
        }
    }
    if shadows.iter().any(|shadow| shadow.inset) {
        let Some(Rounded(padding_local)) = view.padding_box(geometry_piece) else {
            return;
        };
        let padding_abs = local_to_abs(padding_local, paint_border_rect, paint_origin);
        let padding_radii = style.map_or([borders_shadows::CornerRadius::ZERO; 4], |cv| {
            style_extract::padding_clip_elliptical_radii(cv, bounds)
        });
        let padding_circular = borders_shadows::shadow_radii(padding_radii);
        let radii_xy = Some(elliptical_radii_xy(padding_radii));
        borders_shadows::paint_box_shadows(
            sink,
            padding_abs,
            padding_circular,
            corner_shapes,
            &shadows,
            Some(true),
            radii_xy,
            borders_shadows::OutsetShadowClip::ToBorderShape,
        );
    }
    let grid_piece = grid_child_id.unwrap_or(fragment);
    if let Some(cv) = style {
        if borders_shadows::is_collapsed_table_style(cv) {
            if let Some(node) = node {
                borders_shadows::paint_collapsed_table_borders(
                    sink,
                    doc,
                    view,
                    Some(node),
                    grid_piece,
                    paint_origin,
                    viewport_clip,
                );
            }
        } else {
            let has_border = border_widths.top > 0.0
                || border_widths.right > 0.0
                || border_widths.bottom > 0.0
                || border_widths.left > 0.0;
            let collapsed_cell = borders_shadows::is_collapsed_border_cell_style(cv)
                && has_collapsed_table_ancestor(view, doc, fragment);
            let borderless_part = borders_shadows::is_separated_borderless_table_part(cv);
            let border_image_painted = if border_image::has_border_image_source(cv)
                && !collapsed_cell
                && !suppress_empty_table
                && !borderless_part
            {
                if let Some(node) = node {
                    sink.begin_part(node, PaintPartKind::Border);
                }
                let painted = border_image::paint_border_image(
                    sink,
                    cv,
                    node.or(pseudo_origin),
                    bounds,
                    border_widths,
                    resources,
                );
                if node.is_some() {
                    sink.end_part();
                }
                painted
            } else {
                false
            };
            if !border_image_painted
                && has_border
                && !collapsed_cell
                && !suppress_empty_table
                && !borderless_part
            {
                let spec = style_extract::extract_border_spec(cv, border_widths, bounds);
                if let Some(node) = node {
                    sink.begin_part(node, PaintPartKind::Border);
                }
                let gap = fieldset_gap.filter(|gap| gap.width > 0.0 && gap.height > 0.0);
                if let Some(gap) = gap {
                    let x0 = bounds.x.min(gap.x);
                    let y0 = bounds.y.min(gap.y);
                    let x1 = (bounds.x + bounds.width).max(gap.x + gap.width);
                    let y1 = (bounds.y + bounds.height).max(gap.y + gap.height);
                    let area_rect = PhysicalRect {
                        x: x0,
                        y: y0,
                        width: x1 - x0,
                        height: y1 - y0,
                    };
                    let mut area = borders_shadows::build_contour_path_elliptical(
                        area_rect,
                        [borders_shadows::CornerRadius::ZERO; 4],
                        borders_shadows::CornerShape::Round,
                    );
                    let hole = borders_shadows::build_contour_path_elliptical(
                        gap,
                        [borders_shadows::CornerRadius::ZERO; 4],
                        borders_shadows::CornerShape::Round,
                    );
                    area.extend(hole.reverse_subpaths().elements().iter().copied());
                    sink.push_clip(ClipShape::Path(area));
                    borders_shadows::paint_borders(sink, bounds, &spec);
                    sink.pop_clip();
                } else {
                    borders_shadows::paint_borders(sink, bounds, &spec);
                }
                if node.is_some() {
                    sink.end_part();
                }
            }
        }
    } else if borders_shadows::is_anonymous_collapsed_table_root(doc, view, piece) {
        borders_shadows::paint_collapsed_table_borders(
            sink,
            doc,
            view,
            None,
            grid_piece,
            paint_origin,
            viewport_clip,
        );
    }
    if !paint_column_rules(
        sink,
        view,
        style,
        fragment,
        geometry_piece,
        paint_border_rect,
        border_rect,
        paint_origin,
        scroll,
    ) {
        return;
    }
    let extra_layer = box_id.and_then(|box_id| {
        marker_image_layer(doc, node, box_id, bounds, resources)
            .or_else(|| content_image_layer(box_id, bounds, resources))
    });
    if let Some(layer) = extra_layer {
        backgrounds_text::paint_backgrounds(sink, None, bounds, radii, viewport_clip, &[layer]);
    }
    let text = view.field_text(fragment);
    if let Some((node, text)) = node.zip(text) {
        let field = text_field::TextField {
            doc,
            node,
            style,
            text,
            view,
            piece,
            abs_origin: entry.abs_origin,
            scroll: view.scroll_offset_in(scroll, fragment),
            bounds,
            provider: resources,
        };
        field.paint(sink);
        return;
    }
    paint_replaced_content(
        sink,
        doc,
        view,
        fragment,
        entry.abs_origin,
        bounds,
        style,
        resources,
    );
}

#[cold]
#[inline(never)]
fn paint_outline_entry<S: PaintSink>(
    sink: &mut S,
    style: Option<&style::properties::ComputedValues>,
    node: Option<NodeId>,
    bounds: PhysicalRect,
) {
    let Some((cv, outline)) =
        style.and_then(|cv| style_extract::extract_outline(cv).map(|outline| (cv, outline)))
    else {
        return;
    };
    let radii = style_extract::border_radii(cv, bounds);
    if let Some(node) = node {
        sink.begin_part(node, PaintPartKind::Outline);
    }
    borders_shadows::paint_outline(
        sink,
        bounds,
        radii,
        outline.width,
        outline.offset,
        outline.style,
        outline.color,
    );
    if node.is_some() {
        sink.end_part();
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn paint_column_rules<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    style: Option<&style::properties::ComputedValues>,
    fragment: Piece,
    geometry_piece: Piece,
    paint_border_rect: PhysicalRect,
    border_rect: PhysicalRect,
    paint_origin: PhysicalPoint,
    scroll: &wave_layout::query::ScrollState,
) -> bool {
    let Some(info) = view.column_info(fragment) else {
        return true;
    };
    let Some(cv) = style else {
        return true;
    };
    let Some((rule_width, color)) = style_extract::extract_column_rule(cv) else {
        return true;
    };
    let Some(Rounded(content_local)) = view.content_box(geometry_piece) else {
        return false;
    };
    let mut content_abs = local_to_abs(content_local, paint_border_rect, paint_origin);
    let scroll_offset = content_scroll(view, fragment, scroll);
    content_abs.x -= scroll_offset.x;
    content_abs.y -= scroll_offset.y;
    use style::values::computed::{DirectionProperty, WritingModeProperty};
    let used = info.used_columns.max(1);
    let box_style = cv.get_inherited_box();
    let (mode, direction) = (*box_style.get_writing_mode(), *box_style.get_direction());
    let vertical = !matches!(mode, WritingModeProperty::HorizontalTb);
    let reversed = match (mode, direction) {
        (WritingModeProperty::SidewaysLr, DirectionProperty::Ltr) => true,
        (_, DirectionProperty::Rtl) => true,
        _ => false,
    };
    // Column rules are content: they follow the box's scroll offset and clip to its
    // own overflow like its children.
    let rule_clip = if view.clips_overflow(fragment) {
        let axes = style_extract::overflow_clips_axes(cv);
        let Some(Rounded(padding_local)) = view.padding_box(geometry_piece) else {
            return false;
        };
        let mut rect = local_to_abs(padding_local, paint_border_rect, paint_origin);
        let reach_x = ((!axes.0) as u8) as f32 * 1.0e6;
        let reach_y = ((!axes.1) as u8) as f32 * 1.0e6;
        rect.x -= reach_x;
        rect.width += reach_x * 2.0;
        rect.y -= reach_y;
        rect.height += reach_y * 2.0;
        let radii = style_extract::padding_clip_elliptical_radii(cv, border_rect);
        Some(clip_shape_for_radii(rect, radii))
    } else {
        None
    };
    let clipped = rule_clip.is_some();
    if let Some(clip) = rule_clip {
        sink.push_clip(clip);
    }
    for i in 1..used {
        let offset = i as f32 * (info.width + info.gap) - info.gap * 0.5;
        let rect = column_rule_rect(content_abs, offset, rule_width, vertical, reversed);
        sink.fill_rect(rect.pixel_snapped(), color);
    }
    if clipped {
        sink.pop_clip();
    }
    true
}

/// The image `frag` draws if it is the image box of a list marker. The item names the image, but
/// `currentColor` in a gradient is the color of the marker, which a `::marker` rule can change.
fn marker_image_layer(
    doc: &Document,
    node: Option<NodeId>,
    box_id: wave_layout::BoxId,
    rect: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<backgrounds_text::BackgroundLayer> {
    if node.is_some() {
        return None;
    }
    let source = resources?.pseudo_box(box_id)?;
    if !source.pseudo.is_marker() {
        return None;
    }
    let item = doc.computed_style(source.origin)?;
    let marker = doc.probe_pseudo_style(source.origin, source.pseudo);
    let current = style_extract::current_color(marker.as_deref().unwrap_or(&item));
    style_extract::extract_marker_image_layer(&item, source.origin, rect, &current, resources)
}

/// The picture of a `content: url()` box, which fills its own replaced box.
fn content_image_layer(
    box_id: wave_layout::BoxId,
    rect: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<backgrounds_text::BackgroundLayer> {
    let (image_hash, _, _) = resources?.content_image(box_id)?;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    Some(backgrounds_text::BackgroundLayer::TiledImage {
        image_hash,
        tile_size: PhysicalSize {
            width: rect.width,
            height: rect.height,
        },
        tile_position: PhysicalPoint {
            x: rect.x,
            y: rect.y,
        },
        repeat_x: false,
        repeat_y: false,
        clip: Some(ClipShape::Rect(rect)),
    })
}

fn has_collapsed_table_ancestor(view: LayoutView, doc: &Document, piece: Piece) -> bool {
    let mut current = view.parent(piece);
    while let Some(piece) = current {
        if !view.contains(piece) {
            return false;
        }
        if let Some(node) = view.node(piece) {
            if let Some(cv) = doc.primary_styles(node) {
                if borders_shadows::is_collapsed_table_style(&*cv) {
                    return true;
                }
            }
        } else if borders_shadows::anonymous_fragment_has_collapsed_dom_ancestor(doc, view, piece) {
            return true;
        }
        current = view.parent(piece);
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn paint_backgrounds_clipped_to_cells<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    bounds: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
    viewport_clip: PhysicalRect,
    layers: &[backgrounds_text::BackgroundLayer],
    cells: impl Iterator<Item = PhysicalRect>,
    origin: PhysicalPoint,
) {
    for cell in cells {
        let clip = PhysicalRect {
            x: origin.x + cell.x,
            y: origin.y + cell.y,
            width: cell.width,
            height: cell.height,
        }
        .pixel_snapped();
        if !stacking::rects_intersect(clip, viewport_clip) {
            continue;
        }
        sink.push_clip(ClipShape::Rect(clip));
        backgrounds_text::paint_backgrounds(sink, node, bounds, radii, viewport_clip, layers);
        sink.pop_clip();
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_background_layers<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    node: Option<NodeId>,
    bounds: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
    viewport_clip: PhysicalRect,
    layers: &[backgrounds_text::BackgroundLayer],
    is_table_part: bool,
    paint_origin: PhysicalPoint,
) {
    let part_cells = if is_table_part {
        borders_shadows::table_part_cell_rects(doc, view, piece)
    } else {
        Vec::new()
    };
    if part_cells.is_empty() {
        backgrounds_text::paint_backgrounds(sink, node, bounds, radii, viewport_clip, layers);
    } else {
        paint_backgrounds_clipped_to_cells(
            sink,
            node,
            bounds,
            radii,
            viewport_clip,
            layers,
            part_cells.into_iter(),
            paint_origin,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_table_column_backgrounds<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    table_node: NodeId,
    grid: Piece,
    grid_origin: PhysicalPoint,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) {
    let Some(table_cv) = doc.primary_styles(table_node) else {
        return;
    };
    let rtl = matches!(
        *table_cv.get_inherited_box().get_direction(),
        style::values::computed::DirectionProperty::Rtl
    );
    let Some((xs, ys)) = borders_shadows::table_grid_axes(doc, view, grid) else {
        return;
    };
    let columns = borders_shadows::table_columns_for_paint(doc, table_node, rtl);
    if columns.is_empty() {
        return;
    }
    let cells = borders_shadows::table_grid_cell_rects(doc, view, grid);
    let mut index = 0usize;
    while index < columns.len() {
        let group = columns[index].1;
        let start = index;
        let mut end = index + 1;
        if group.is_some() {
            while end < columns.len() && columns[end].1 == group {
                end += 1;
            }
            let grid_end = end.min(xs.len() - 1);
            if start < grid_end {
                if let Some(group_node) = group {
                    paint_table_column_box(
                        sink,
                        doc,
                        group_node,
                        grid_origin,
                        &xs,
                        &ys,
                        &cells,
                        start,
                        grid_end,
                        viewport_clip,
                        resources,
                    );
                }
            }
            index = end;
        } else {
            index += 1;
        }
    }
    for (index, (node, _)) in columns.iter().enumerate() {
        let Some(node) = *node else {
            continue;
        };
        let grid_end = (index + 1).min(xs.len() - 1);
        if index < grid_end {
            paint_table_column_box(
                sink,
                doc,
                node,
                grid_origin,
                &xs,
                &ys,
                &cells,
                index,
                grid_end,
                viewport_clip,
                resources,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_table_column_box<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    node: NodeId,
    grid_origin: PhysicalPoint,
    xs: &[f32],
    ys: &[f32],
    cells: &[PhysicalRect],
    start: usize,
    end: usize,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) {
    let Some(cv) = doc.primary_styles(node) else {
        return;
    };
    let bounds = PhysicalRect {
        x: grid_origin.x + xs[start],
        y: grid_origin.y + ys[0],
        width: (xs[end] - xs[start]).max(0.0),
        height: (ys[ys.len() - 1] - ys[0]).max(0.0),
    }
    .pixel_snapped();
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return;
    }
    let radii = [borders_shadows::CornerRadius::ZERO; 4];
    let layers = style_extract::extract_background_layers_with_viewport(
        &*cv,
        Some(node),
        bounds,
        bounds,
        bounds,
        radii,
        PhysicalEdges::default(),
        PhysicalEdges::default(),
        resources,
        Some(viewport_clip),
    );
    if layers.is_empty() {
        return;
    }
    let (left, right) = (xs[start], xs[end]);
    paint_backgrounds_clipped_to_cells(
        sink,
        Some(node),
        bounds,
        radii,
        viewport_clip,
        &layers,
        cells
            .iter()
            .copied()
            .filter(|cell| cell.x < right - 0.05 && cell.x + cell.width > left + 0.05),
        grid_origin,
    );
}

pub(crate) fn elliptical_radii_xy(radii: [borders_shadows::CornerRadius; 4]) -> [f32; 8] {
    let mut xy = [0.0_f32; 8];
    for (index, radius) in radii.iter().enumerate() {
        xy[index * 2] = radius.rx.max(0.0);
        xy[index * 2 + 1] = radius.ry.max(0.0);
    }
    xy
}

fn local_to_abs(
    local: PhysicalRect,
    border_rect: PhysicalRect,
    abs_origin: PhysicalPoint,
) -> PhysicalRect {
    PhysicalRect {
        x: abs_origin.x + local.x - border_rect.x,
        y: abs_origin.y + local.y - border_rect.y,
        width: local.width,
        height: local.height,
    }
    .pixel_snapped()
}

fn hash_str(value: &str) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish()
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn paint_replaced_content<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
    bounds: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    resources: Option<&dyn PaintResourceProvider>,
) {
    let Some(node) = view.node(piece) else {
        return;
    };
    let el = doc.element(node);
    let replaced = el.and_then(|el| el.replaced());
    let resource = resources.and_then(|provider| provider.replaced(node));
    let is_html_iframe = el.is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "iframe");
    if replaced.is_none() && resource.is_none() && !is_html_iframe {
        let paints_control = doc.default_form_control_state(node).is_some_and(|state| {
            !matches!(
                state,
                FormControlState::TextInput { .. } | FormControlState::TextArea { .. }
            )
        });
        if !paints_control {
            let radii = style.map_or([borders_shadows::CornerRadius::ZERO; 4], |cv| {
                style_extract::border_radii(cv, bounds)
            });
            if effects_replaced::replaced_clip_shape(bounds, radii).is_none() {
                return;
            }
        }
    }
    let Some(Rounded(content_local)) = view.content_box(piece) else {
        return;
    };
    let Some(Rounded(border_rect)) = view.border_box(piece) else {
        return;
    };
    let content_box = local_to_abs(content_local, border_rect, abs_origin);
    let fit = style.map_or(effects_replaced::ObjectFit::Fill, |cv| {
        style_extract::object_fit(cv)
    });
    let object_position = style.map_or_else(
        effects_replaced::default_object_position,
        style_extract::extract_object_position,
    );
    let radii = style.map_or([borders_shadows::CornerRadius::ZERO; 4], |cv| {
        style_extract::border_radii(cv, bounds)
    });
    let clip = effects_replaced::replaced_clip_shape(bounds, radii);
    let clipped = clip.is_some();
    if let Some(clip) = clip {
        sink.push_clip(clip);
    }
    let overflow_clip =
        svg_overflow_clip(doc, node, content_box, style, replaced, resource.as_ref());
    let overflow_clipped = overflow_clip.is_some();
    if let Some(clip) = overflow_clip {
        sink.push_clip(clip);
    }
    let iframe = is_html_iframe
        || matches!(replaced, Some(ReplacedData::Iframe { .. }))
        || matches!(resource, Some(ReplacedResource::Iframe { .. }));
    if iframe {
        sink.begin_part(node, PaintPartKind::Iframe);
    }
    let handled = if iframe {
        sink.draw_iframe_node(node, content_box)
    } else {
        draw_replaced_hook(sink, node, content_box, replaced, resource.as_ref())
    };
    if !handled {
        paint_replaced_fallback(
            sink,
            doc,
            node,
            content_box,
            bounds,
            style,
            replaced,
            resource.as_ref(),
            fit,
            object_position,
        );
    }
    if iframe {
        sink.end_part();
    }
    if overflow_clipped {
        sink.pop_clip();
    }
    if clipped {
        sink.pop_clip();
    }
}

fn svg_overflow_clip(
    doc: &Document,
    node: NodeId,
    content_box: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    replaced: Option<&ReplacedData>,
    resource: Option<&ReplacedResource>,
) -> Option<ClipShape> {
    let is_svg = matches!(replaced, Some(ReplacedData::Svg(_)))
        || matches!(resource, Some(ReplacedResource::Svg(_)));
    if !is_svg {
        return None;
    }
    let is_html_img = doc.element(node).is_some_and(|el| {
        let local: &str = doc.tag_name(el);
        el.ns().is_html() && local.eq_ignore_ascii_case("img")
    });
    let (clip_x, clip_y) = if is_html_img {
        (true, true)
    } else {
        style.map_or((true, true), style_extract::overflow_clips_axes)
    };
    effects_replaced::replaced_overflow_clip_shape(content_box, clip_x, clip_y)
}

fn draw_replaced_hook<S: PaintSink>(
    sink: &mut S,
    node: NodeId,
    rect: PhysicalRect,
    replaced: Option<&ReplacedData>,
    resource: Option<&ReplacedResource>,
) -> bool {
    match replaced {
        Some(ReplacedData::Image(state)) => sink.draw_image_node(node, rect, &state.src),
        Some(ReplacedData::Svg(_)) => sink.draw_svg_node(node, rect),
        Some(ReplacedData::Canvas { .. }) => sink.draw_canvas_node(node, rect),
        Some(ReplacedData::Iframe { .. }) => sink.draw_iframe_node(node, rect),
        Some(ReplacedData::FormControl(_)) | None => match resource {
            Some(ReplacedResource::Svg(_)) => sink.draw_svg_node(node, rect),
            Some(ReplacedResource::Canvas(_)) => sink.draw_canvas_node(node, rect),
            Some(ReplacedResource::Iframe { .. }) => sink.draw_iframe_node(node, rect),
            Some(ReplacedResource::Image(_)) | None => false,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_replaced_fallback<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    node: NodeId,
    content_box: PhysicalRect,
    bounds: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    replaced: Option<&ReplacedData>,
    resource: Option<&ReplacedResource>,
    fit: effects_replaced::ObjectFit,
    object_position: [style::values::computed::LengthPercentage; 2],
) {
    if let Some(resource) = resource {
        match resource {
            ReplacedResource::Image(image) => {
                let fit = image.object_fit.unwrap_or(fit);
                effects_replaced::paint_replaced_image_with_position(
                    sink,
                    Some(node),
                    content_box,
                    image.natural_width,
                    image.natural_height,
                    fit,
                    object_position,
                    image.image_hash,
                );
            }
            ReplacedResource::Svg(svg) => {
                paint_svg_resource(sink, node, content_box, svg);
            }
            ReplacedResource::Canvas(canvas) => {
                sink.begin_part(node, PaintPartKind::Canvas);
                sink.draw_image_ref(content_box, canvas.image_hash);
                sink.end_part();
            }
            ReplacedResource::Iframe { image_hash } => {
                sink.draw_image_ref(content_box, *image_hash);
            }
        }
        return;
    }
    if let Some(ReplacedData::Image(state)) = replaced {
        let (w, h) = if state.natural_width > 0.0 && state.natural_height > 0.0 {
            (state.natural_width, state.natural_height)
        } else {
            (content_box.width, content_box.height)
        };
        effects_replaced::paint_replaced_image_with_position(
            sink,
            Some(node),
            content_box,
            w,
            h,
            fit,
            object_position,
            hash_str(&state.src),
        );
        return;
    }
    let default_state;
    let form_state = match replaced {
        Some(ReplacedData::FormControl(state)) => Some(state),
        None => {
            default_state = doc.default_form_control_state(node).filter(|state| {
                matches!(
                    state,
                    FormControlState::Range { .. }
                        | FormControlState::Select { .. }
                        | FormControlState::Checkbox { .. }
                        | FormControlState::Radio { .. }
                )
            });
            default_state.as_ref()
        }
        _ => None,
    };
    if let Some(state) = form_state {
        let accent = style.map_or(Rgba8::new(0, 95, 204, 255), style_extract::accent_color);
        let (font_size, _) = style.map_or((16.0, 19.2), style_extract::form_control_metrics);
        let appearance_none = appearance(style) == style::values::computed::Appearance::None;
        // Without its native look a checkbox or radio button is an ordinary box with no mark.
        if appearance_none
            && matches!(
                state,
                FormControlState::Checkbox { .. } | FormControlState::Radio { .. }
            )
        {
            return;
        }
        let ctx = FormControlContext {
            accent,
            text_color: control_text_color(style),
            font_size,
            draw_box: draws_native_box(style),
            appearance_none,
        };
        if let Some(spec) = form_control_spec(state, &ctx) {
            backgrounds_text::paint_form_control(sink, Some(node), bounds, &spec);
        }
    }
}

fn appearance(
    style: Option<&style::properties::ComputedValues>,
) -> style::values::computed::Appearance {
    style.map_or(style::values::computed::Appearance::None, |cv| {
        cv.get_box().appearance
    })
}

/// Whether a control shows the box of its native look, which a page replaces with any background
/// or border of its own.
pub(crate) fn draws_native_box(style: Option<&style::properties::ComputedValues>) -> bool {
    use style::values::computed::Appearance;
    let has_author_box = style.is_some_and(|cv| {
        let borders = style_extract::computed_border_widths(cv);
        style_extract::has_background(cv)
            || borders.top > 0.0
            || borders.right > 0.0
            || borders.bottom > 0.0
            || borders.left > 0.0
    });
    !has_author_box && !matches!(appearance(style), Appearance::None | Appearance::BaseSelect)
}

pub(crate) fn control_text_color(style: Option<&style::properties::ComputedValues>) -> Rgba8 {
    style.map_or(Rgba8::BLACK, |cv| {
        style_extract::absolute_to_rgba8(&style_extract::current_color(cv))
    })
}

fn placeholder_color(doc: &Document, node: NodeId) -> Rgba8 {
    doc.pseudo_style(node, style::selector_parser::PseudoElement::Placeholder)
        .map_or(backgrounds_text::PLACEHOLDER_COLOR, |cv| {
            style_extract::absolute_to_rgba8(&style_extract::current_color(&cv))
        })
}

fn paint_svg_resource<S: PaintSink>(
    sink: &mut S,
    node: NodeId,
    content_box: PhysicalRect,
    svg: &SvgResource,
) {
    sink.begin_part(node, PaintPartKind::Svg);
    let scale_x = if svg.natural_width > 0.0 {
        content_box.width / svg.natural_width
    } else {
        1.0
    };
    let scale_y = if svg.natural_height > 0.0 {
        content_box.height / svg.natural_height
    } else {
        1.0
    };
    sink.push_transform([
        f64::from(scale_x),
        0.0,
        0.0,
        f64::from(scale_y),
        f64::from(content_box.x),
        f64::from(content_box.y),
    ]);
    for command in &svg.commands {
        match command {
            SvgPaintCommand::FillPath { path, color } => sink.fill_path(path, *color),
            SvgPaintCommand::StrokePath { path, width, color } => {
                sink.stroke_path(path, *width, *color);
            }
        }
    }
    sink.pop_transform();
    sink.end_part();
}

struct FormControlContext {
    accent: Rgba8,
    text_color: Rgba8,
    font_size: f32,
    draw_box: bool,
    appearance_none: bool,
}

/// What to paint for a control, or `None` for a text field. Those need the lines of their text,
/// which are in their fragment.
fn form_control_spec(
    state: &FormControlState,
    ctx: &FormControlContext,
) -> Option<backgrounds_text::FormControlPaintSpec> {
    use backgrounds_text::FormControlPaintSpec as Spec;
    let spec = match state {
        FormControlState::TextInput { .. } | FormControlState::TextArea { .. } => return None,
        FormControlState::Checkbox { checked, .. } => Spec::Checkbox {
            checked: *checked,
            accent: ctx.accent,
        },
        FormControlState::Radio { checked } => Spec::Radio {
            checked: *checked,
            accent: ctx.accent,
        },
        FormControlState::Range {
            value, min, max, ..
        } => {
            let range = max - min;
            let fraction = if range > 0.0 {
                ((value - min) / range).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            Spec::Range {
                fraction,
                accent: ctx.accent,
            }
        }
        FormControlState::Select { label, .. } => Spec::Select {
            label: label.clone(),
            text_color: ctx.text_color,
            font_size: ctx.font_size,
            draw_box: ctx.draw_box,
            appearance_none: ctx.appearance_none,
        },
        FormControlState::Button { label } => Spec::Select {
            label: label.clone(),
            text_color: ctx.text_color,
            font_size: ctx.font_size,
            draw_box: ctx.draw_box,
            appearance_none: false,
        },
    };
    Some(spec)
}

#[cfg(test)]
mod tests;
