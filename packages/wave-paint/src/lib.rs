// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Direct display-list painting and KSC0/PDF sink interfaces for Kitesurf.

pub mod backgrounds_text;
pub mod border_image;
pub mod borders_shadows;
pub mod box_styles;
pub mod effects_replaced;
pub mod fieldset;
pub mod ksc0_sink;
mod reference_filter;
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
use wave_layout::view::{LayoutView, LineCache, Piece, Rounded};
use style::values::computed::BackgroundClip;
use wave_text::fonts::FontRegistry;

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

    /// Paint-work units for one tile of a background image, when known.
    fn background_image_work(&self, _node: NodeId, _url: &str) -> Option<u64> {
        None
    }

    /// Return `(image_hash, natural_width, natural_height)` for a `content: url()` box.
    fn content_image(&self, _box_id: wave_layout::BoxId) -> Option<(u64, f32, f32)> {
        None
    }

    /// True when the font of `_cv` needs a synthetic oblique for the requested font style.
    /// Takes a style, not a node, because a pseudo-element can name its own fonts.
    fn synthetic_oblique(
        &self,
        _cv: &style::properties::ComputedValues,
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

/// Default cap on simultaneously active effect layers.
pub(crate) const DEFAULT_MAX_LAYERS: u32 = 128;
/// Retained glyph scratch capacity above this glyph count is released after a paint.
const PAINT_SCRATCH_KEEP: usize = 1024;

/// Top-level paint coordinator over a laid-out `LayoutView`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayListBuilder {
    pub max_layers: u32,
    omit_background: bool,
    glyph_scratch: Vec<PaintGlyph>,
    line_scratch: backgrounds_text::LineScratch,
    frames: Vec<ActiveFrame>,
    plan: stacking::StackingPlan,
    work_budget: Option<u64>,
}

impl DisplayListBuilder {
    /// Create a display list builder with the default layer cap.
    pub fn new() -> Self {
        Self {
            max_layers: DEFAULT_MAX_LAYERS,
            omit_background: false,
            glyph_scratch: Vec::new(),
            line_scratch: backgrounds_text::LineScratch::default(),
            frames: Vec::new(),
            plan: stacking::StackingPlan::default(),
            work_budget: Some(backgrounds_text::PAINT_WORK_BUDGET),
        }
    }

    /// Skip the fallback opaque white viewport fill painted before canvas backgrounds.
    pub fn set_omit_background(&mut self, omit: bool) {
        self.omit_background = omit;
    }

    /// Paint a laid-out `FragmentTree` into `sink` in CSS Appendix E stacking order.
    pub fn paint_document<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
    ) -> &stacking::StackingPlan {
        self.paint_view_impl(
            doc,
            LayoutView::for_paint(fragments),
            scroll,
            viewport_clip,
            sink,
            None,
            None,
            None,
        )
    }

    /// Paint a laid-out `LayoutView` into `sink` in CSS Appendix E stacking order.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_view<S: PaintSink>(
        &mut self,
        doc: &Document,
        view: LayoutView<'_>,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        fonts: &FontRegistry,
    ) -> &stacking::StackingPlan {
        self.paint_view_with_resources(doc, view, scroll, viewport_clip, sink, None, fonts)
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
        self.paint_view_impl(
            doc,
            LayoutView::for_paint(fragments),
            scroll,
            viewport_clip,
            sink,
            resources,
            None,
            None,
        )
    }

    /// Paint a `LayoutView` with host-supplied resources for replaced elements and backgrounds.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn paint_view_with_resources<S: PaintSink>(
        &mut self,
        doc: &Document,
        view: LayoutView<'_>,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
        fonts: &FontRegistry,
    ) -> &stacking::StackingPlan {
        self.paint_view_impl(
            doc,
            view,
            scroll,
            viewport_clip,
            sink,
            resources,
            None,
            Some(fonts),
        )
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
        self.paint_view_impl(
            doc,
            LayoutView::for_paint(fragments),
            scroll,
            viewport_clip,
            sink,
            resources,
            Some(cache),
            None,
        )
    }

    /// Paint a `LayoutView` with host-supplied resources, reusing style facts across pages.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_view_with_resources_cached<S: PaintSink>(
        &mut self,
        doc: &Document,
        view: LayoutView<'_>,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
        cache: &mut stacking::PlanStyleCache,
        fonts: &FontRegistry,
    ) -> &stacking::StackingPlan {
        self.paint_view_impl(
            doc,
            view,
            scroll,
            viewport_clip,
            sink,
            resources,
            Some(cache),
            Some(fonts),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn paint_view_impl<S: PaintSink>(
        &mut self,
        doc: &Document,
        view: LayoutView<'_>,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
        cache: Option<&mut stacking::PlanStyleCache>,
        fonts: Option<&FontRegistry>,
    ) -> &stacking::StackingPlan {
        let line_cache = fonts.and_then(|fonts| view.line_cache(fonts));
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
        let mut work_budget = self
            .work_budget
            .map(|_| backgrounds_text::PAINT_WORK_BUDGET);
        let paint_canvas =
            |sink: &mut S,
             canvas: &mut Option<(NodeId, Vec<backgrounds_text::BackgroundLayer>)>,
             work_budget: &mut Option<u64>| {
                let Some((node, layers)) = canvas.take() else {
                    return;
                };
                if !layers.is_empty() {
                    backgrounds_text::paint_backgrounds_bounded(
                        sink,
                        Some(node),
                        viewport_clip,
                        [borders_shadows::CornerRadius::ZERO; 4],
                        viewport_clip,
                        &layers,
                        work_budget,
                    );
                }
            };
        let mut canvas_painted = false;
        if canvas_entry.is_none() {
            paint_canvas(sink, &mut canvas, &mut work_budget);
            canvas_painted = true;
        }
        self.glyph_scratch.clear();
        let selection = selected_text::SelectedTexts::of(doc);
        let mut layer_budget = self.max_layers as usize;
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
                    &mut layer_budget,
                    &mut *frames,
                    &mut suppressed_depth,
                );
                marker_index += 1;
            }
            if !canvas_painted && canvas_entry == Some(index) {
                canvas_painted = true;
                if suppressed_depth == 0 {
                    paint_canvas(sink, &mut canvas, &mut work_budget);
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
                &mut layer_budget,
                &mut self.glyph_scratch,
                &mut self.line_scratch,
                &mut work_budget,
                line_cache.as_ref(),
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
                &mut layer_budget,
                &mut *frames,
                &mut suppressed_depth,
            );
            marker_index += 1;
        }
        if !canvas_painted {
            paint_canvas(sink, &mut canvas, &mut work_budget);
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
    layer_budget: &mut usize,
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
            match begin_effect_scope(
                styles,
                view,
                piece,
                abs_origin,
                node_id,
                border_rect,
                sink,
                layer_budget,
            ) {
                Some(guard) => frames.push(ActiveFrame::EffectApplied(guard)),
                None => {
                    frames.push(ActiveFrame::EffectSuppressed);
                    *suppressed_depth += 1;
                }
            }
        }
        stacking::ScopeMarkerKind::EndEffectScope { .. } => match frames.pop() {
            Some(ActiveFrame::EffectApplied(guard)) => {
                effects_replaced::pop_effects(sink, guard, layer_budget);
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
    layer_budget: &mut usize,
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
            Some(effects_replaced::push_effects(sink, &spec, layer_budget))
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
            let local: &str = &el.local_name;
            if el.ns.is_html() && local.eq_ignore_ascii_case(name) {
                return Some(id);
            }
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    None
}

fn shift_rect(rect: PhysicalRect, dx: f32, dy: f32) -> PhysicalRect {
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
    layer_budget: &mut usize,
    glyph_scratch: &mut Vec<PaintGlyph>,
    line_scratch: &mut backgrounds_text::LineScratch,
    work_budget: &mut Option<u64>,
    line_cache: Option<&LineCache<'_>>,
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
            let ctx = backgrounds_text::LinePaintContext {
                doc: Some(doc),
                frag_node: node,
                abs_origin: entry.abs_origin,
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
                layer_budget,
                glyph_scratch,
                line_scratch,
                line_cache,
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
        borders_shadows::paint_box_shadows_with_budget(
            sink,
            bounds,
            circular_radii,
            corner_shapes,
            &shadows,
            false,
            None,
            outset_shadow_clip,
            work_budget,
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
                    backgrounds_text::paint_backgrounds_bounded(
                        sink,
                        node,
                        bounds,
                        radii,
                        viewport_clip,
                        std::slice::from_ref(&layer),
                        work_budget,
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
                    let part_cells = if is_table_part {
                        borders_shadows::table_part_cell_rects(doc, view, piece)
                    } else {
                        Vec::new()
                    };
                    if part_cells.is_empty() {
                        backgrounds_text::paint_backgrounds_bounded(
                            sink,
                            node,
                            bounds,
                            radii,
                            viewport_clip,
                            &layers,
                            work_budget,
                        );
                    } else {
                        paint_backgrounds_clipped_to_cells(
                            sink,
                            node,
                            bounds,
                            radii,
                            viewport_clip,
                            &layers,
                            part_cells.into_iter(),
                            paint_origin,
                            work_budget,
                        );
                    }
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
                    work_budget,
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
        borders_shadows::paint_box_shadows_with_budget(
            sink,
            padding_abs,
            padding_circular,
            corner_shapes,
            &shadows,
            true,
            radii_xy,
            borders_shadows::OutsetShadowClip::ToBorderShape,
            work_budget,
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
                    borders_shadows::paint_borders_with_budget(sink, bounds, &spec, work_budget);
                    sink.pop_clip();
                } else {
                    borders_shadows::paint_borders_with_budget(sink, bounds, &spec, work_budget);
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
        backgrounds_text::paint_backgrounds_bounded(
            sink,
            None,
            bounds,
            radii,
            viewport_clip,
            &[layer],
            work_budget,
        );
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
    let clips = view.clips_overflow(fragment);
    let scroll_offset = if clips && view.root_piece() != Some(fragment) {
        view.scroll_offset_in(scroll, fragment)
    } else {
        PhysicalPoint::default()
    };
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
    let rule_clip = if clips {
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
        work: None,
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
    work_budget: &mut Option<u64>,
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
        backgrounds_text::paint_backgrounds_bounded(
            sink,
            node,
            bounds,
            radii,
            viewport_clip,
            layers,
            work_budget,
        );
        sink.pop_clip();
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
    work_budget: &mut Option<u64>,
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
                        work_budget,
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
                work_budget,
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
    work_budget: &mut Option<u64>,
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
        work_budget,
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
    let replaced = doc.element(node).and_then(|el| el.replaced());
    let resource = resources.and_then(|provider| provider.replaced(node));
    if replaced.is_none() && resource.is_none() {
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
    let iframe = matches!(replaced, Some(ReplacedData::Iframe { .. }))
        || matches!(resource, Some(ReplacedResource::Iframe { .. }))
        || doc
            .element(node)
            .is_some_and(|el| el.ns.is_html() && &*el.local_name == "iframe");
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
        let local: &str = &el.local_name;
        el.ns.is_html() && local.eq_ignore_ascii_case("img")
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
fn draws_native_box(style: Option<&style::properties::ComputedValues>) -> bool {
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

fn control_text_color(style: Option<&style::properties::ComputedValues>) -> Rgba8 {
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
mod tests {
    use super::{
        BlendModeKind, BoxShadowParams, CanvasResource, ClipShape, DisplayListBuilder, FilterOp,
        ImageResource, NullSink, PaintGlyphRun, PaintPartKind, PaintResourceProvider, PaintSink,
        ReplacedResource, Rgba8, SvgPaintCommand, SvgResource,
    };
    use crate::ksc0_sink::{Ksc0Sink, WIRE_VERSION};
    use kurbo::BezPath;
    use std::collections::HashMap;
    use wave_dom::element::{FormControlState, ReplacedData};
    use wave_dom::{Document, NodeId};
    use wave_layout::box_tree::{BoxTree, PseudoSource};
    use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
    use wave_layout::{BoxId, LayoutEngine};
    use wave_text::TextContext;

    #[derive(Default)]
    struct RecordingSink {
        events: Vec<String>,
        fills: Vec<(PhysicalRect, Rgba8)>,
        rounded_fills: Vec<(PhysicalRect, [f32; 4], Rgba8)>,
        paths: Vec<(BezPath, Rgba8)>,
        strokes: Vec<(BezPath, f32, Rgba8)>,
        gradients: Vec<(&'static str, PhysicalRect)>,
        shadows: Vec<BoxShadowParams>,
        glyph_colors: Vec<Rgba8>,
        parts: Vec<PaintPartKind>,
        layers: Vec<(BlendModeKind, f32)>,
        layer_filters: Vec<Vec<FilterOp>>,
        layer_clips: Vec<Option<ClipShape>>,
        backdrop_filters: Vec<Vec<FilterOp>>,
        clips: Vec<ClipShape>,
        transforms: Vec<[f64; 6]>,
        scroll: (f32, f32),
        images: Vec<(PhysicalRect, u64)>,
        hook_svg: Vec<(NodeId, PhysicalRect)>,
        hook_canvas: Vec<(NodeId, PhysicalRect)>,
        hook_iframe: Vec<(NodeId, PhysicalRect)>,
        hook_image: Vec<(NodeId, PhysicalRect, String)>,
        text_hints: Vec<String>,
        handle_svg: bool,
        handle_canvas: bool,
        handle_iframe: bool,
        handle_image: bool,
    }

    impl PaintSink for RecordingSink {
        fn push_transform(&mut self, matrix: [f64; 6]) {
            self.transforms.push(matrix);
            self.events.push("transform".into());
        }
        fn pop_transform(&mut self) {
            self.events.push("/transform".into());
        }
        fn push_clip(&mut self, clip: ClipShape) {
            self.clips.push(clip);
            self.events.push("clip".into());
        }
        fn pop_clip(&mut self) {
            self.events.push("/clip".into());
        }
        fn push_opacity(&mut self, alpha: f32) {
            self.layers.push((BlendModeKind::Normal, alpha));
            self.events.push(format!("opacity:{alpha}"));
        }
        fn pop_opacity(&mut self) {
            self.events.push("/opacity".into());
        }
        fn push_layer_filter(&mut self, filters: &[FilterOp]) {
            self.layer_filters.push(filters.to_vec());
            self.events.push("layer_filter".into());
        }
        fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, clip: Option<ClipShape>) {
            self.layers.push((blend, alpha));
            self.layer_clips.push(clip);
            self.events.push(format!("layer:{alpha}"));
        }
        fn pop_layer(&mut self) {
            self.events.push("/layer".into());
        }
        fn push_backdrop_filter(&mut self, _clip: ClipShape, filters: &[FilterOp]) {
            self.backdrop_filters.push(filters.to_vec());
            self.events.push("backdrop".into());
        }
        fn pop_backdrop_filter(&mut self) {
            self.events.push("/backdrop".into());
        }
        fn set_viewport_scroll(&mut self, scroll_x: f32, scroll_y: f32) {
            self.scroll = (scroll_x, scroll_y);
        }
        fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
            self.fills.push((rect, color));
            self.events.push(format!("fill:{:?}", color.0));
        }
        fn fill_rounded_rect(&mut self, rect: PhysicalRect, radii: [f32; 4], color: Rgba8) {
            self.rounded_fills.push((rect, radii, color));
            self.fills.push((rect, color));
            self.events.push(format!("rfill:{:?}", color.0));
        }
        fn stroke_rect(&mut self, _rect: PhysicalRect, width: f32, color: Rgba8) {
            self.events
                .push(format!("stroke_rect:{:?}:{width}", color.0));
        }
        fn fill_path(&mut self, path: &BezPath, color: Rgba8) {
            self.paths.push((path.clone(), color));
            self.events.push(format!("path:{:?}", color.0));
        }
        fn stroke_path(&mut self, path: &BezPath, width: f32, color: Rgba8) {
            self.strokes.push((path.clone(), width, color));
            self.events
                .push(format!("stroke_path:{:?}:{width}", color.0));
        }
        fn draw_box_shadow(&mut self, shadow: BoxShadowParams) {
            self.shadows.push(shadow);
            self.events.push("shadow".into());
        }
        fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
            self.glyph_colors.push(run.color);
            self.events.push(format!("glyph:{:?}", run.color.0));
        }
        fn draw_linear_gradient(
            &mut self,
            rect: PhysicalRect,
            _start: [f32; 2],
            _end: [f32; 2],
            _stops: &[super::GradientStop],
        ) {
            self.gradients.push(("linear", rect));
            self.events.push("linear_gradient".into());
        }
        fn draw_radial_gradient(
            &mut self,
            rect: PhysicalRect,
            _center: [f32; 2],
            _radii: [f32; 2],
            _stops: &[super::GradientStop],
        ) {
            self.gradients.push(("radial", rect));
            self.events.push("radial_gradient".into());
        }
        fn draw_conic_gradient(
            &mut self,
            rect: PhysicalRect,
            _center: [f32; 2],
            _angle_deg: f32,
            _stops: &[super::GradientStop],
        ) {
            self.gradients.push(("conic", rect));
            self.events.push("conic_gradient".into());
        }
        fn draw_image_ref(&mut self, rect: PhysicalRect, image_hash: u64) {
            self.images.push((rect, image_hash));
            self.events.push(format!("image:{image_hash}"));
        }
        fn draw_svg_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
            self.hook_svg.push((node, rect));
            self.handle_svg
        }
        fn draw_canvas_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
            self.hook_canvas.push((node, rect));
            self.handle_canvas
        }
        fn draw_iframe_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
            self.hook_iframe.push((node, rect));
            self.handle_iframe
        }
        fn draw_image_node(&mut self, node: NodeId, rect: PhysicalRect, src: &str) -> bool {
            self.hook_image.push((node, rect, src.to_string()));
            self.handle_image
        }
        fn begin_text_run_hint(&mut self, text: &str) {
            self.text_hints.push(format!("begin:{text}"));
        }
        fn end_text_run_hint(&mut self) {
            self.text_hints.push("end".into());
        }
        fn begin_part(&mut self, _node: NodeId, part: PaintPartKind) {
            self.parts.push(part);
            self.events.push(format!("part_begin:{part:?}"));
        }
        fn end_part(&mut self) {
            self.events.push("part_end".into());
        }
    }

    fn layout_html(html: &str) -> (Document, LayoutEngine) {
        let mut doc = Document::from_html(html);
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        (doc, layout)
    }

    fn paint_html(html: &str, viewport: PhysicalRect) -> RecordingSink {
        let (doc, layout) = layout_html(html);
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport,
            &mut sink,
        );
        sink
    }

    fn viewport() -> PhysicalRect {
        PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 200.0,
        }
    }

    fn index_of(sink: &RecordingSink, needle: &str) -> Option<usize> {
        sink.events.iter().position(|event| event.contains(needle))
    }

    fn scope_depths_at(sink: &RecordingSink, pos: usize) -> (usize, usize, usize) {
        let (mut clips, mut layers, mut transforms) = (0usize, 0usize, 0usize);
        for event in &sink.events[..pos] {
            match event.as_str() {
                "clip" => clips += 1,
                "/clip" => clips = clips.saturating_sub(1),
                "/layer" => layers = layers.saturating_sub(1),
                "/transform" => transforms = transforms.saturating_sub(1),
                other if other.starts_with("layer:") => layers += 1,
                "transform" => transforms += 1,
                _ => {}
            }
        }
        (clips, layers, transforms)
    }

    fn red() -> [u8; 4] {
        [255, 0, 0, 255]
    }

    fn green() -> [u8; 4] {
        [0, 255, 0, 255]
    }

    fn blue() -> [u8; 4] {
        [0, 0, 255, 255]
    }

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

    #[test]
    fn pseudo_contexts_paint_children_over_own_background() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:absolute;background:rgb(255,0,0);width:40px;height:40px'>\
               <div style='background:rgb(0,0,255);width:10px;height:10px'></div>\
             </div>\
             <div style='float:left;background:rgb(0,255,0);width:30px;height:30px'>\
               <div style='background:rgb(255,255,0);width:5px;height:5px'></div>\
             </div></body></html>",
            viewport(),
        );
        let red_pos = sink
            .events
            .iter()
            .position(|e| e == "fill:[255, 0, 0, 255]")
            .expect("red");
        let blue_pos = sink
            .events
            .iter()
            .position(|e| e == "fill:[0, 0, 255, 255]")
            .expect("blue");
        let green_pos = sink
            .events
            .iter()
            .position(|e| e == "fill:[0, 255, 0, 255]")
            .expect("green");
        let yellow_pos = sink
            .events
            .iter()
            .position(|e| e == "fill:[255, 255, 0, 255]")
            .expect("yellow");
        assert!(
            red_pos < blue_pos,
            "positioned child must paint over parent background"
        );
        assert!(
            green_pos < yellow_pos,
            "float child must paint over float background"
        );
        assert!(green_pos < red_pos, "floats paint before positioned auto");
    }

    #[test]
    fn block_background_precedes_later_sibling_and_text_paints_last() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='background:rgb(255,0,0);color:rgb(0,0,0)'>Hi</div>\
             <div style='background:rgb(0,255,0);width:10px;height:10px'></div>\
             </body></html>",
            viewport(),
        );
        let red_pos = index_of(&sink, "fill:[255, 0, 0, 255]").expect("first block bg");
        let green_pos = index_of(&sink, "fill:[0, 255, 0, 255]").expect("second block bg");
        let glyph_pos = index_of(&sink, "glyph:").expect("text glyph");
        assert!(red_pos < green_pos, "first block background is Step 4");
        assert!(
            green_pos < glyph_pos,
            "text paints in Step 7 above later sibling background"
        );
    }

    #[test]
    fn visibility_hidden_skips_self_and_paints_visible_descendants() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='visibility:hidden;background:rgb(255,0,0)'>\
               <div style='visibility:visible;background:rgb(0,0,255);width:20px;height:20px'></div>\
               <span style='visibility:visible;color:rgb(0,128,0)'>shown</span>\
             </div></body></html>",
            viewport(),
        );
        assert!(index_of(&sink, "fill:[255, 0, 0, 255]").is_none());
        assert!(index_of(&sink, "fill:[0, 0, 255, 255]").is_some());
        assert!(index_of(&sink, "glyph:[0, 128, 0, 255]").is_some());
    }

    #[test]
    fn group_opacity_pushes_one_layer_and_zero_suppresses_subtree() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='opacity:0.5;background:rgb(255,0,0);width:40px;height:40px'>\
               <div style='background:rgb(0,0,255);width:10px;height:10px'></div>\
             </div></body></html>",
            viewport(),
        );
        assert_eq!(sink.layers, vec![(BlendModeKind::Normal, 0.5)]);
        let layer_pos = index_of(&sink, "layer:0.5").expect("layer");
        let red_pos = index_of(&sink, "fill:[255, 0, 0, 255]").expect("parent fill");
        let blue_pos = index_of(&sink, "fill:[0, 0, 255, 255]").expect("child fill");
        let pop_pos = index_of(&sink, "/layer").expect("pop layer");
        assert!(layer_pos < red_pos && red_pos < blue_pos && blue_pos < pop_pos);
        let zero = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='opacity:0;background:rgb(255,0,0)'>text\
               <div style='background:rgb(0,0,255);width:10px;height:10px'></div>\
             </div></body></html>",
            viewport(),
        );
        assert!(zero.fills.iter().all(|(_, color)| *color == Rgba8::WHITE));
        assert!(zero.glyph_colors.is_empty());
    }

    #[test]
    fn html_and_body_canvas_backgrounds_propagate() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:20px}</style></head>\
             <body style='background:rgb(0,0,255)'><html style='background:rgb(255,0,0)'>\
             </html></body></html>",
            viewport(),
        );
        let red_fills: Vec<_> = sink
            .fills
            .iter()
            .filter(|(_, color)| color.0 == red())
            .collect();
        assert_eq!(red_fills.len(), 1, "html background paints once on canvas");
        assert_eq!(red_fills[0].0, viewport());

        let body_sink = paint_html(
            "<!doctype html><html><head><style>body{margin:20px}</style></head>\
             <body style='background:rgb(0,0,255)'></body></html>",
            viewport(),
        );
        let blue_fills: Vec<_> = body_sink
            .fills
            .iter()
            .filter(|(_, color)| color.0 == blue())
            .collect();
        assert_eq!(
            blue_fills.len(),
            1,
            "body background propagates to canvas once"
        );
        assert_eq!(blue_fills[0].0, viewport());
    }

    #[test]
    fn inline_span_uses_own_color_and_background() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='color:rgb(0,0,0)'><span style='color:rgb(255,0,0);background:rgb(255,255,0)'>Hello</span></div>\
             </body></html>",
            viewport(),
        );
        assert!(index_of(&sink, "fill:[255, 255, 0, 255]").is_some());
        assert!(index_of(&sink, "glyph:[255, 0, 0, 255]").is_some());
        assert!(index_of(&sink, "glyph:[0, 0, 0, 255]").is_none());
    }

    #[test]
    fn rounded_background_border_and_overflow_clip() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:100px;height:50px;border-radius:10px;border:2px solid rgb(0,0,0);\
             background:rgb(255,0,0);overflow:hidden'>\
               <div style='width:200px;height:200px;background:rgb(0,0,255)'></div>\
             </div></body></html>",
            viewport(),
        );
        assert!(sink
            .rounded_fills
            .iter()
            .any(|(_, radii, color)| color.0 == red() && radii.iter().all(|&r| r > 0.0)));
        assert!(!sink.paths.is_empty(), "rounded border ring path");
        assert!(sink.clips.iter().any(|clip| matches!(
            clip,
            ClipShape::RoundedRect { radii, .. } if radii.iter().all(|&r| r > 0.0)
        )));
    }

    #[test]
    fn gradients_shadows_outline_decoration_and_3d_borders() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:80px;height:40px;background:linear-gradient(to right, rgb(255,0,0), rgb(0,0,255));\
             box-shadow:2px 3px 4px rgb(0,0,0), inset 0 0 2px rgb(255,0,0);\
             outline:2px solid rgb(0,255,0);border:8px groove rgb(120,120,120);\
             text-decoration:underline;text-decoration-color:rgb(255,0,0);color:rgb(0,0,0)'>Hi</div>\
             <div style='width:40px;height:40px;background:radial-gradient(circle, rgb(255,0,0), rgb(0,0,255))'></div>\
             </body></html>",
            viewport(),
        );
        assert!(sink.gradients.iter().any(|(kind, _)| *kind == "linear"));
        assert!(sink.gradients.iter().any(|(kind, _)| *kind == "radial"));
        assert!(sink.shadows.iter().any(|s| !s.inset));
        assert!(sink.shadows.iter().any(|s| s.inset));
        assert!(sink.paths.iter().any(|(_, color)| color.0 == green()));
        assert!(sink
            .fills
            .iter()
            .any(|(_, color)| color.0 == red() && color.0[3] == 255));
        let border_colors: Vec<_> = sink
            .paths
            .iter()
            .filter(|(_, color)| {
                color.0[0] == color.0[1] && color.0[1] == color.0[2] && color.0[0] != 0
            })
            .map(|(_, color)| color.0)
            .collect();
        assert!(border_colors.len() >= 2);
    }

    #[test]
    fn transform_filter_scroll_and_border_part() {
        let (doc, mut layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:20px;height:20px;transform:scale(2);transform-origin:50% 50%;\
             filter:blur(2px);border:1px solid rgb(0,0,0);background:rgb(255,0,0)'></div>\
             </body></html>",
        );
        let root = layout.fragments().root().expect("root");
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        assert_eq!(sink.scroll, (0.0, 0.0));
        assert!(
            sink.transforms.iter().any(|m| {
                (m[0] - 2.0).abs() < 1e-5
                    && (m[3] - 2.0).abs() < 1e-5
                    && (m[4] + 11.0).abs() < 1e-3
                    && (m[5] + 11.0).abs() < 1e-3
            }),
            "transforms: {:?}",
            sink.transforms
        );
        assert!(sink.layer_filters.iter().any(|filters| {
            matches!(filters.as_slice(), [FilterOp::GaussianBlur(v)] if (*v - 2.0).abs() < 1e-5)
        }));
        assert!(sink.parts.contains(&PaintPartKind::Border));
        layout
            .scroll_mut()
            .set(root, PhysicalPoint { x: 0.0, y: 30.0 });
        let mut ksc0 = Ksc0Sink::new(200, 200, false);
        let mut builder = DisplayListBuilder::new();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut ksc0,
        );
        let bytes = ksc0.finish();
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(bytes[20..24].try_into().unwrap()), 30);
        let mut filter_sink = Ksc0Sink::new(200, 200, false);
        let mut builder = DisplayListBuilder::new();
        builder.paint_document(
            &doc,
            layout.fragments(),
            &wave_layout::query::ScrollState::default(),
            viewport(),
            &mut filter_sink,
        );
        let filter_bytes = filter_sink.finish();
        let flags = u32::from_le_bytes(filter_bytes[41..45].try_into().unwrap());
        assert_ne!(flags & (1 << 1), 0, "filter flag must be set");
    }

    #[test]
    fn a_styled_input_paints_its_computed_border_once() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head>\
             <body><input id='f'></body></html>",
        );
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        let borders = sink
            .parts
            .iter()
            .filter(|part| matches!(part, PaintPartKind::Border))
            .count();
        assert_eq!(borders, 1);
    }

    struct TestProvider {
        resources: HashMap<NodeId, ReplacedResource>,
    }

    impl PaintResourceProvider for TestProvider {
        fn replaced(&self, node: NodeId) -> Option<ReplacedResource> {
            self.resources.get(&node).cloned()
        }
    }

    #[test]
    fn replaced_elements_use_resource_provider_and_form_controls() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <img id='pic' src='a.png' width='40' height='20'>\
             <canvas id='cv' width='30' height='30'></canvas>\
             <svg id='svg' width='20' height='20'></svg>\
             <input id='cb' type='checkbox' checked style='width:16px;height:16px'>\
             </body></html>",
        );
        let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
        let cv = doc.query_selector(doc.root(), "#cv").unwrap().unwrap();
        let svg = doc.query_selector(doc.root(), "#svg").unwrap().unwrap();
        let cb = doc.query_selector(doc.root(), "#cb").unwrap().unwrap();
        doc.element_mut(cb).unwrap().ensure_rare().replaced = Some(Box::new(
            ReplacedData::FormControl(FormControlState::Checkbox {
                checked: true,
                indeterminate: false,
            }),
        ));
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let mut resources = HashMap::new();
        resources.insert(
            pic,
            ReplacedResource::Image(ImageResource {
                image_hash: 111,
                natural_width: 40.0,
                natural_height: 20.0,
                object_fit: None,
            }),
        );
        resources.insert(
            cv,
            ReplacedResource::Canvas(CanvasResource { image_hash: 222 }),
        );
        resources.insert(
            svg,
            ReplacedResource::Svg(SvgResource {
                commands: vec![SvgPaintCommand::FillPath {
                    path: {
                        let mut p = BezPath::new();
                        p.move_to((0.0, 0.0));
                        p.line_to((10.0, 0.0));
                        p.line_to((10.0, 10.0));
                        p.close_path();
                        p
                    },
                    color: Rgba8::new(10, 20, 30, 255),
                }],
                natural_width: 20.0,
                natural_height: 20.0,
            }),
        );
        let provider = TestProvider { resources };
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document_with_resources(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
            Some(&provider),
        );
        assert!(sink.images.iter().any(|(_, hash)| *hash == 111));
        assert!(sink.images.iter().any(|(_, hash)| *hash == 222));
        assert!(sink.parts.contains(&PaintPartKind::Image));
        assert!(sink.parts.contains(&PaintPartKind::Canvas));
        assert!(sink.parts.contains(&PaintPartKind::Svg));
        assert!(sink
            .parts
            .contains(&PaintPartKind::Checkbox { checked: true }));
    }

    #[test]
    fn replaced_images_svg_and_canvas_clip_to_elliptical_border_radius() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:0}
             .r{border-radius:10px / 5px;width:40px;height:20px}</style></head><body>
             <img id='pic' class='r' src='a.png'>
             <canvas id='cv' class='r' width='40' height='20'></canvas>
             <svg id='svg' class='r' width='40' height='20'></svg>
             </body></html>",
        );
        let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
        let cv = doc.query_selector(doc.root(), "#cv").unwrap().unwrap();
        let svg = doc.query_selector(doc.root(), "#svg").unwrap().unwrap();
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let mut resources = HashMap::new();
        resources.insert(
            pic,
            ReplacedResource::Image(ImageResource {
                image_hash: 111,
                natural_width: 40.0,
                natural_height: 20.0,
                object_fit: None,
            }),
        );
        resources.insert(
            cv,
            ReplacedResource::Canvas(CanvasResource { image_hash: 222 }),
        );
        resources.insert(
            svg,
            ReplacedResource::Svg(SvgResource {
                commands: Vec::new(),
                natural_width: 40.0,
                natural_height: 20.0,
            }),
        );
        let provider = TestProvider { resources };
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document_with_resources(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
            Some(&provider),
        );
        let elliptical = sink
            .clips
            .iter()
            .filter(|clip| {
                matches!(clip, ClipShape::RoundedRectElliptical { radii, .. }
                    if (radii[0].rx - 10.0).abs() < 1e-3 && (radii[0].ry - 5.0).abs() < 1e-3)
            })
            .count();
        assert_eq!(
            elliptical, 3,
            "image, canvas and svg each get a rounded clip"
        );
    }

    #[test]
    fn transformed_child_is_clipped_in_ancestor_space() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:50px;height:50px;overflow:hidden'>\
               <div style='width:20px;height:20px;transform:translateX(10px);background:rgb(255,0,0)'></div>\
             </div></body></html>",
            viewport(),
        );
        let clip_pos = index_of(&sink, "clip").expect("clip");
        let transform_pos = index_of(&sink, "transform").expect("transform");
        let pop_transform = index_of(&sink, "/transform").expect("pop transform");
        let pop_clip = index_of(&sink, "/clip").expect("pop clip");
        assert!(clip_pos < transform_pos);
        assert!(pop_transform < pop_clip);
    }

    #[test]
    fn oof_child_inside_opacity_parent_stays_in_layer() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:relative;width:100px;height:100px'>\
               <div style='opacity:0.5;width:40px;height:40px'>\
                 <div style='position:absolute;left:10px;top:10px;width:20px;height:20px;background:rgb(255,0,0)'></div>\
               </div>\
             </div></body></html>",
            viewport(),
        );
        let layer = index_of(&sink, "layer:0.5").expect("opacity layer");
        let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("red fill");
        let pop = index_of(&sink, "/layer").expect("pop layer");
        assert!(layer < fill && fill < pop);
    }

    #[test]
    fn culled_opacity_parent_still_wraps_visible_child() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:0;height:0;opacity:0.5'>\
               <div style='width:20px;height:20px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
            viewport(),
        );
        let layer = index_of(&sink, "layer:0.5").expect("opacity layer");
        let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("red fill");
        let pop = index_of(&sink, "/layer").expect("pop layer");
        assert!(layer < fill && fill < pop);
    }

    #[test]
    fn overflow_hidden_clips_own_text() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:40px;height:20px;overflow:hidden;white-space:nowrap;color:rgb(0,0,0)'>Long overflow text</div>\
             </body></html>",
            viewport(),
        );
        let clip = index_of(&sink, "clip").expect("own clip");
        let glyph = index_of(&sink, "glyph:").expect("glyph");
        let pop = index_of(&sink, "/clip").expect("pop clip");
        assert!(clip < glyph && glyph < pop);
    }

    #[test]
    fn transformed_offscreen_element_is_painted() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:absolute;left:500px;top:10px;width:20px;height:20px;\
             transform:translateX(-500px);background:rgb(255,0,0)'></div>\
             </body></html>",
            viewport(),
        );
        assert!(index_of(&sink, "fill:[255, 0, 0, 255]").is_some());
    }

    #[test]
    fn inset_box_shadow_uses_padding_box_and_radii() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='box-sizing:border-box;width:100px;height:60px;border:10px solid rgb(0,0,0);\
             padding:5px;border-radius:20px;box-shadow:inset 0 0 4px rgb(255,0,0)'></div>\
             </body></html>",
            viewport(),
        );
        let inset = sink
            .shadows
            .iter()
            .find(|shadow| shadow.inset)
            .expect("inset shadow");
        assert!((inset.rect.x - 10.0).abs() < 1e-3);
        assert!((inset.rect.y - 10.0).abs() < 1e-3);
        assert!((inset.rect.width - 80.0).abs() < 1e-3);
        assert!((inset.rect.height - 40.0).abs() < 1e-3);
        assert!(inset
            .radii
            .iter()
            .all(|radius| (*radius - 10.0).abs() < 1e-3));
    }

    #[test]
    fn elliptical_overflow_clip_emits_elliptical_shape() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:60px;height:40px;border-radius:10px / 5px;overflow:hidden'>\
               <div style='width:20px;height:20px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
            viewport(),
        );
        assert!(sink.clips.iter().any(|clip| matches!(
            clip,
            ClipShape::RoundedRectElliptical { radii, .. }
                if (radii[0].rx - 10.0).abs() < 1e-3 && (radii[0].ry - 5.0).abs() < 1e-3
        )));
    }

    #[test]
    fn canvas_background_uses_root_rects_and_attachment_scroll() {
        let paint_with_scroll = |attachment: &str| -> PhysicalRect {
            let html = format!(
                "<!doctype html><html><head><style>\
                 body{{margin:0;padding:10px;width:80px;height:40px;\
                 background-image:linear-gradient(rgb(255,0,0), rgb(0,0,255));\
                 background-attachment:{attachment}}}\
                 </style></head><body></body></html>"
            );
            let (doc, mut layout) = layout_html(&html);
            let root = layout.fragments().root().expect("root");
            layout
                .scroll_mut()
                .set(root, PhysicalPoint { x: 0.0, y: 20.0 });
            let mut builder = DisplayListBuilder::new();
            let mut sink = RecordingSink::default();
            builder.paint_document(
                &doc,
                layout.fragments(),
                layout.scroll(),
                viewport(),
                &mut sink,
            );
            sink.gradients
                .iter()
                .find(|(kind, _)| *kind == "linear")
                .map(|(_, rect)| *rect)
                .expect("canvas gradient")
        };
        let scroll = paint_with_scroll("scroll");
        let fixed = paint_with_scroll("fixed");
        assert!((scroll.y - (fixed.y - 20.0)).abs() < 1e-3);
        assert!((scroll.x - fixed.x).abs() < 1e-3);
    }

    #[test]
    fn canvas_position_box_follows_html_border_box() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:20px;height:40px;\
             background:rgb(255,0,0)}</style></head><body></body></html>",
        );
        doc.resolve_styles();
        let html = doc
            .query_selector(doc.root(), "html")
            .expect("html selector")
            .expect("html node");
        let viewport = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };
        let mut tree = wave_layout::fragment::FragmentTree::new();
        let root_box = wave_layout::BoxId::from_index(0).expect("root box id");
        let html_box = wave_layout::BoxId::from_index(1).expect("html box id");
        let root = tree.alloc_fragment(wave_layout::fragment::FragmentInit::new(
            root_box, None, viewport,
        ));
        let html_rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 80.0,
        };
        let html_frag = tree.alloc_fragment(wave_layout::fragment::FragmentInit::new(
            html_box,
            Some(html),
            html_rect,
        ));
        tree.append_child(root, html_frag);
        tree.set_root(root);
        let view = wave_layout::view::LayoutView::for_paint(&tree);
        let position = super::canvas_position_box(
            &doc,
            view,
            html,
            viewport,
            PhysicalPoint { x: 0.0, y: 0.0 },
        );
        assert_eq!(position.border_rect, html_rect);
    }

    #[test]
    fn propagated_body_gradient_fills_viewport_without_body_clip() {
        let sink = paint_html(
            "<!doctype html><html><head><style>html{width:200px;height:200px}\
             body{margin:0;padding:20px;width:50px;height:40px;\
             background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255))}</style></head>\
             <body></body></html>",
            viewport(),
        );
        let (_, rect) = sink
            .gradients
            .iter()
            .find(|(kind, _)| *kind == "linear")
            .expect("propagated body gradient");
        assert!((rect.x - 0.0).abs() < 1e-3 && (rect.y - 0.0).abs() < 1e-3);
        assert!((rect.width - 200.0).abs() < 1e-3 && (rect.height - 200.0).abs() < 1e-3);
        assert!(
            sink.clips.is_empty(),
            "propagated body gradient must not be clipped: {:?}",
            sink.clips
        );
    }

    #[test]
    fn empty_body_propagated_gradient_paints_nothing() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0;\
             background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255));\
             background-repeat:no-repeat}</style></head><body></body></html>",
            viewport(),
        );
        assert!(
            sink.gradients.is_empty(),
            "empty body propagated gradient must paint nothing: {:?}",
            sink.gradients
        );
    }

    #[test]
    fn background_attachment_fixed_is_per_layer_on_element_and_canvas() {
        let element_sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:50px;height:50px;\
             background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255)),linear-gradient(rgb(0,255,0),rgb(255,255,0));\
             background-attachment:fixed,scroll;background-repeat:no-repeat'></div>\
             </body></html>",
            viewport(),
        );
        let rects: Vec<PhysicalRect> = element_sink
            .gradients
            .iter()
            .map(|(_, rect)| *rect)
            .collect();
        assert_eq!(rects.len(), 2, "two background layers: {rects:?}");
        assert!(
            rects
                .iter()
                .any(|r| (r.width - 200.0).abs() < 1e-3 && (r.height - 200.0).abs() < 1e-3),
            "fixed layer sizes to viewport: {rects:?}"
        );
        assert!(
            rects
                .iter()
                .any(|r| (r.width - 50.0).abs() < 1e-3 && (r.height - 50.0).abs() < 1e-3),
            "scroll layer sizes to element: {rects:?}"
        );

        let html = "<!doctype html><html><head><style>html{width:200px;height:200px}\
            body{margin:0;padding:10px;width:80px;height:40px;\
            background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255)),linear-gradient(rgb(0,255,0),rgb(255,255,0));\
            background-attachment:fixed,scroll;background-repeat:no-repeat}</style></head>\
            <body></body></html>";
        let (doc, mut layout) = layout_html(html);
        let root = layout.fragments().root().expect("root");
        layout
            .scroll_mut()
            .set(root, PhysicalPoint { x: 0.0, y: 20.0 });
        let mut builder = DisplayListBuilder::new();
        let mut canvas_sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut canvas_sink,
        );
        let canvas_rects: Vec<PhysicalRect> = canvas_sink
            .gradients
            .iter()
            .filter(|(kind, _)| *kind == "linear")
            .map(|(_, rect)| *rect)
            .collect();
        assert_eq!(canvas_rects.len(), 2, "two canvas layers: {canvas_rects:?}");
        assert!(
            canvas_rects
                .iter()
                .any(|r| (r.y - 0.0).abs() < 1e-3 && (r.width - 200.0).abs() < 1e-3),
            "fixed canvas layer does not scroll: {canvas_rects:?}"
        );
        assert!(
            canvas_rects
                .iter()
                .any(|r| (r.y + 20.0).abs() < 1e-3 && (r.width - 200.0).abs() < 1e-3),
            "scroll canvas layer scrolls: {canvas_rects:?}"
        );
    }

    #[test]
    fn inline_span_opacity_wraps_inline_block_and_abspos_descendants() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:relative;width:100px;height:100px'>\
               <span style='opacity:0.5'>\
                 <span style='display:inline-block;width:20px;height:20px;background:rgb(255,0,0)'></span>\
                 <div style='position:absolute;left:0;top:20px;width:10px;height:10px;background:rgb(0,0,255)'></div>\
               </span>\
             </div></body></html>",
            viewport(),
        );
        for (name, needle) in [
            ("inline-block", "fill:[255, 0, 0, 255]"),
            ("abspos", "fill:[0, 0, 255, 255]"),
        ] {
            let pos = index_of(&sink, needle).unwrap_or_else(|| panic!("{name} fill"));
            let opened = sink.events[..pos].iter().any(|event| event == "layer:0.5");
            let closed = sink.events[pos..].iter().any(|event| event == "/layer");
            assert!(opened, "{name} must sit inside span opacity layer");
            assert!(closed, "{name} must sit inside span opacity layer");
        }
    }

    #[test]
    fn outline_paints_after_child_background() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:80px;height:80px;outline:10px solid rgb(0,255,0);outline-offset:-10px'>\
               <div style='width:40px;height:40px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
            viewport(),
        );
        let child = index_of(&sink, "fill:[255, 0, 0, 255]").expect("child background");
        let outline = index_of(&sink, "path:[0, 255, 0, 255]").expect("green outline");
        assert!(child < outline, "outline must paint after child background");
        assert!(sink.parts.contains(&PaintPartKind::Outline));
    }

    #[test]
    fn nested_inline_backgrounds_paint_outer_before_inner() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <span style='background:rgb(255,0,0)'><span style='background:rgb(0,0,255)'>X</span></span>\
             </body></html>",
            viewport(),
        );
        let red = index_of(&sink, "fill:[255, 0, 0, 255]").expect("outer red background");
        let blue = index_of(&sink, "fill:[0, 0, 255, 255]").expect("inner blue background");
        assert!(red < blue, "outer span background must paint before inner");
    }

    #[test]
    fn outline_is_not_clipped_by_own_overflow() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:40px;height:20px;overflow:hidden;\
             outline:2px solid rgb(0,255,0)'></div>\
             </body></html>",
            viewport(),
        );
        let pos = index_of(&sink, "path:[0, 255, 0, 255]").expect("outline path");
        let (clips, _, _) = scope_depths_at(&sink, pos);
        assert_eq!(
            clips, 0,
            "outline must not be clipped by own overflow: {:?}",
            sink.events
        );
    }

    #[test]
    fn outline_not_affected_by_sibling_opacity_or_child_transform() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:80px;height:40px;outline:4px solid rgb(0,255,0)'>\
               <div style='width:20px;height:20px;transform:translateX(10px);background:rgb(255,0,0)'></div>\
             </div>\
             <div style='opacity:0.5;width:10px;height:10px;background:rgb(0,0,255)'></div>\
             </body></html>",
            viewport(),
        );
        let pos = index_of(&sink, "path:[0, 255, 0, 255]").expect("outline path");
        let (_, layers, transforms) = scope_depths_at(&sink, pos);
        assert_eq!(
            (layers, transforms),
            (0, 0),
            "outline must not sit in sibling or child scope: {:?}",
            sink.events
        );
    }

    #[test]
    fn filter_layer_clip_covers_overflowing_child() {
        for filter in ["blur(2px)", "grayscale(1)"] {
            let html = format!(
                "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
                 <div style='width:40px;height:20px;filter:{filter}'>\
                   <div style='width:120px;height:20px;background:rgb(255,0,0)'></div>\
                 </div></body></html>"
            );
            let sink = paint_html(&html, viewport());
            assert!(
                sink.layer_filters.iter().any(|filters| !filters.is_empty()),
                "filter {filter} must push a filter layer"
            );
            for clip in sink.layer_clips.iter().flatten() {
                if let ClipShape::Rect(rect) = clip {
                    assert!(
                        rect.x + rect.width >= 120.0 - 1e-3,
                        "filter {filter} clip must cover overflowing child: {rect:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn filter_layer_clip_does_not_clip_transformed_child() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:40px;height:20px;filter:grayscale(1)'>\
               <div style='width:120px;height:20px;background:rgb(255,0,0)'></div>\
               <div style='width:40px;height:20px;transform:translateX(200px);background:rgb(0,255,0)'></div>\
             </div></body></html>",
            viewport(),
        );
        assert!(
            sink.layer_filters.iter().any(|filters| !filters.is_empty()),
            "filtered container must push a filter layer"
        );
        let clips_transformed = sink.layer_clips.iter().flatten().any(|clip| match clip {
            ClipShape::Rect(rect) => rect.x > 200.0 + 1e-3 || rect.x + rect.width < 240.0 - 1e-3,
            _ => false,
        });
        assert!(
            !clips_transformed,
            "filter layer clip must not clip transformed child x=200..240: {:?}",
            sink.layer_clips
        );
        assert!(index_of(&sink, "fill:[0, 255, 0, 255]").is_some());
    }

    #[test]
    fn inline_nested_filters_compose() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <span style='filter:blur(1px)'><span style='filter:blur(2px)'>hello</span></span>\
             </body></html>",
            viewport(),
        );
        let has_pair = sink.layer_filters.windows(2).any(|pair| {
            matches!(pair[0].as_slice(), [FilterOp::GaussianBlur(v)] if (*v - 1.0).abs() < 1e-5)
                && matches!(pair[1].as_slice(), [FilterOp::GaussianBlur(v)] if (*v - 2.0).abs() < 1e-5)
        });
        assert!(
            has_pair,
            "outer and inner inline filters must compose: {:?}",
            sink.layer_filters
        );
    }

    #[test]
    fn root_backdrop_filter_is_ignored() {
        let sink = paint_html(
            "<!doctype html><html style='background:rgb(0,128,0);backdrop-filter:invert(1)'>\
             <body><div style='width:10px;height:10px;backdrop-filter:blur(2px)'></div>\
             </body></html>",
            viewport(),
        );
        assert_eq!(
            sink.backdrop_filters,
            vec![vec![FilterOp::GaussianBlur(2.0)]]
        );
    }

    #[test]
    fn inline_reference_filter_blurs_like_blur_function() {
        let paint = |filter: &str| {
            let html = format!(
                "<!doctype html><html><body><span style=\"filter:{filter}\">hello</span>\
                 </body></html>"
            );
            paint_html(&html, viewport()).layer_filters
        };
        let svg = "url(&quot;data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'>\
                   <filter id='b'><feGaussianBlur stdDeviation='4'/></filter></svg>#b&quot;)";
        let reference = paint(svg);
        assert!(!reference.is_empty());
        assert_eq!(reference, paint("blur(4px)"));
    }

    #[test]
    fn inline_ancestor_opacity_applies_to_inner_span_background() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <span style='opacity:0.5'><span style='background:rgb(255,0,0)'>text</span></span>\
             </body></html>",
            viewport(),
        );
        let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("inner span background");
        let mut opacities = Vec::new();
        for event in &sink.events[..fill] {
            if let Some(alpha) = event.strip_prefix("opacity:") {
                opacities.push(alpha.parse::<f32>().expect("opacity alpha"));
            } else if event == "/opacity" {
                opacities.pop();
            }
        }
        assert_eq!(
            opacities.last().copied(),
            Some(0.5),
            "inner background must inherit ancestor opacity: {:?}",
            sink.events
        );
        assert!(
            sink.glyph_colors.iter().any(|color| color.0[3] == 128),
            "text must not double-apply ancestor opacity: {:?}",
            sink.glyph_colors
        );
    }

    struct BoxTreeProvider<'a>(&'a BoxTree);
    impl PaintResourceProvider for BoxTreeProvider<'_> {
        fn generating_pseudo(&self, box_id: BoxId) -> Option<PseudoSource> {
            self.0.generating_pseudo(box_id)
        }
        fn pseudo_box(&self, box_id: BoxId) -> Option<PseudoSource> {
            self.0.pseudo_box(box_id)
        }
    }

    #[test]
    fn each_generated_run_takes_the_color_of_its_own_pseudo() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0;color:#000}\
             b::before{content:'x';color:rgb(255,0,0)} b::after{content:'y';color:rgb(0,255,0)}\
             li::marker{color:rgb(0,0,255)} ul{list-style-position:inside}\
             i{display:contents} i::after{display:contents;content:'z';color:rgb(255,0,0)}\
             </style></head><body><p><b>-</b></p><ol><li>-</li></ol><ul><li>-</li></ul>\
             <p><i>-</i></p></body></html>",
        );
        let mut sink = RecordingSink::default();
        DisplayListBuilder::new().paint_document_with_resources(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
            Some(&BoxTreeProvider(layout.boxes())),
        );
        let colors = &sink.glyph_colors;
        let count = |color| colors.iter().filter(|c| c.0 == color).count();
        assert!(count(red()) >= 2, "::before, contents: {colors:?}");
        assert!(count(green()) >= 1, "::after: {colors:?}");
        assert!(count(blue()) >= 2, "both markers: {colors:?}");
        assert_eq!(count(Rgba8::BLACK.0), 4, "DOM text only: {colors:?}");
    }

    #[test]
    fn generated_text_paints_with_the_inherited_text_fill() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}\
             :root{color:rgb(255,0,0);-webkit-text-fill-color:rgb(0,255,0)}\
             #gen::before{content:'x'} li span{visibility:hidden}</style></head><body>\
             <div id='gen'></div><ol><li id='item'><span>a</span></li></ol></body></html>",
        );
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document_with_resources(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
            Some(&BoxTreeProvider(layout.boxes())),
        );
        assert!(
            sink.glyph_colors.len() >= 2,
            "::before and marker runs: {:?}",
            sink.glyph_colors
        );
        assert!(
            sink.glyph_colors.iter().all(|color| color.0 == green()),
            "node-less text must take the fill, not color or black: {:?}",
            sink.glyph_colors
        );
    }

    #[test]
    fn inline_effects_respect_max_layers_zero_and_cap_128() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <span style='filter:grayscale(1)'>x</span></body></html>",
        );
        let mut builder = DisplayListBuilder::new();
        builder.max_layers = 0;
        let mut zero = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut zero,
        );
        assert!(
            zero.layer_filters.is_empty(),
            "zero budget must push no filter layer: {:?}",
            zero.events
        );
        assert!(
            !zero.events.iter().any(|event| event.starts_with("layer:")),
            "zero budget must push no layer: {:?}",
            zero.events
        );

        let mut html =
            String::from("<!doctype html><html><head><style>body{margin:0}</style></head><body>");
        for _ in 0..200 {
            html.push_str("<div style='opacity:0.5'>");
        }
        html.push_str("<span style='filter:blur(1px)'>x</span>");
        for _ in 0..200 {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        let (doc, layout) = layout_html(&html);
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        let mut depth = 0usize;
        let mut max_depth = 0usize;
        for event in &sink.events {
            if event.starts_with("layer:") {
                depth += 1;
                max_depth = max_depth.max(depth);
            } else if event == "/layer" {
                depth = depth.saturating_sub(1);
            }
        }
        assert!(
            max_depth <= 128,
            "active layer depth {max_depth} exceeded max_layers"
        );
        assert!(
            sink.layer_filters.is_empty(),
            "inline filter must not bypass layer budget: {:?}",
            sink.layer_filters
        );
    }

    #[test]
    fn inline_span_clip_path_clips_its_own_background_and_text() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}\n             #clip{clip-path:inset(0px);background:rgb(255,0,0);color:rgb(0,0,255)}\n             </style></head><body><div style='width:200px'>hello <span id='clip'>world</span></div></body></html>",
            viewport(),
        );
        let span_clip = sink.clips.iter().any(
            |clip| matches!(clip, ClipShape::Rect(rect) if rect.width > 0.0 && rect.width < 200.0),
        );
        assert!(
            span_clip,
            "span clip-path must clip to span bounds: {:?}",
            sink.clips
        );
        let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("span background");
        let glyph = index_of(&sink, "glyph:[0, 0, 255, 255]").expect("span text");
        let (fill_clips, _, _) = scope_depths_at(&sink, fill);
        let (glyph_clips, _, _) = scope_depths_at(&sink, glyph);
        assert!(
            fill_clips > 0,
            "span background must be clipped: {:?}",
            sink.events
        );
        assert!(
            glyph_clips > 0,
            "span text must be clipped: {:?}",
            sink.events
        );
    }

    #[test]
    fn captioned_table_paints_grid_rect_below_caption() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}\n             table{border-collapse:separate;border-spacing:0;width:100px;\n             background:rgb(255,0,0);border:2px solid rgb(0,0,0);\n             outline:2px solid rgb(0,255,0)}\n             caption{height:20px}td{height:30px}</style></head><body>\n             <table><caption>cap</caption><tr><td>cell</td></tr></table>\n             </body></html>",
            viewport(),
        );
        let (rect, _) = sink
            .fills
            .iter()
            .find(|(_, color)| color.0 == red())
            .expect("table background");
        assert!(
            rect.y >= 17.0,
            "table background must start at the grid box below the caption: {rect:?}"
        );
        assert!(
            rect.height < 50.0,
            "table background must exclude the caption height: {rect:?}"
        );
        let black_fills: Vec<_> = sink
            .fills
            .iter()
            .filter(|(_, color)| color.0 == [0, 0, 0, 255])
            .collect();
        assert!(!black_fills.is_empty(), "table border fills");
        assert!(
            black_fills.iter().all(|(rect, _)| rect.y >= 17.0),
            "table border must start at the grid box below the caption: {black_fills:?}"
        );
        let outline = sink
            .paths
            .iter()
            .find(|(_, color)| color.0 == green())
            .map(|(path, _)| kurbo::Shape::bounding_box(path))
            .expect("table outline");
        assert!(
            outline.y0 <= 0.0,
            "table outline must start at the wrapper top including captions: {outline:?}"
        );
    }

    #[test]
    fn inset_box_shadow_carries_elliptical_padding_radii() {
        let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='box-sizing:border-box;width:100px;height:60px;border:10px solid rgb(0,0,0);\
             border-radius:30px / 20px;box-shadow:inset 0 0 4px rgb(255,0,0)'></div>\
             </body></html>",
            viewport(),
        );
        let inset = sink
            .shadows
            .iter()
            .find(|shadow| shadow.inset)
            .expect("inset shadow");
        let xy = inset.radii_xy.expect("elliptical radii pairs");
        assert!(
            (xy[0] - 20.0).abs() < 1e-3 && (xy[1] - 10.0).abs() < 1e-3,
            "padding radii_xy: {xy:?}"
        );
        assert!((xy[2] - 20.0).abs() < 1e-3 && (xy[3] - 10.0).abs() < 1e-3);
    }

    #[test]
    fn default_replaced_hooks_and_text_hints_are_noop() {
        let node = NodeId::from_index(1).expect("node id");
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        };
        let mut null = NullSink::new();
        assert!(!null.draw_svg_node(node, rect));
        assert!(!null.draw_canvas_node(node, rect));
        assert!(!null.draw_iframe_node(node, rect));
        assert!(!null.draw_image_node(node, rect, "a.png"));
        null.begin_text_run_hint("hi");
        null.end_text_run_hint();

        let mut sink = RecordingSink::default();
        sink.begin_text_run_hint("hello");
        sink.end_text_run_hint();
        assert_eq!(sink.text_hints.len(), 2);
        assert_eq!(sink.text_hints[0], "begin:hello");
        assert_eq!(sink.text_hints[1], "end");
    }

    #[test]
    fn replaced_hooks_run_ahead_of_provider_and_fallback_painting() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:0}iframe{border:0}</style></head><body>\
             <img id='pic' src='a.png' width='40' height='20'>\
             <canvas id='cv' width='30' height='30'></canvas>\
             <svg id='svg' width='20' height='20'></svg>\
             <iframe id='fr' width='40' height='20'></iframe>\
             </body></html>",
        );
        let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
        let cv = doc.query_selector(doc.root(), "#cv").unwrap().unwrap();
        let svg = doc.query_selector(doc.root(), "#svg").unwrap().unwrap();
        let fr = doc.query_selector(doc.root(), "#fr").unwrap().unwrap();
        doc.element_mut(pic).unwrap().ensure_rare().replaced = Some(Box::new(ReplacedData::Image(
            wave_dom::element::ImageResourceState {
                src: "a.png".into(),
                natural_width: 40.0,
                natural_height: 20.0,
                loaded: true,
                dims_only: false,
                request_id: 0,
                failed: false,
            },
        )));
        doc.element_mut(fr).unwrap().ensure_rare().replaced =
            Some(Box::new(ReplacedData::Iframe {
                width: 40,
                height: 20,
            }));
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let mut resources = HashMap::new();
        resources.insert(
            pic,
            ReplacedResource::Image(ImageResource {
                image_hash: 111,
                natural_width: 40.0,
                natural_height: 20.0,
                object_fit: None,
            }),
        );
        resources.insert(
            cv,
            ReplacedResource::Canvas(CanvasResource { image_hash: 222 }),
        );
        resources.insert(
            svg,
            ReplacedResource::Svg(SvgResource {
                commands: Vec::new(),
                natural_width: 20.0,
                natural_height: 20.0,
            }),
        );
        resources.insert(fr, ReplacedResource::Iframe { image_hash: 333 });
        let provider = TestProvider { resources };
        let mut sink = RecordingSink {
            handle_svg: true,
            handle_canvas: true,
            handle_iframe: true,
            handle_image: true,
            ..RecordingSink::default()
        };
        let mut builder = DisplayListBuilder::new();
        builder.paint_document_with_resources(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
            Some(&provider),
        );
        assert_eq!(sink.hook_svg.len(), 1);
        assert_eq!(sink.hook_svg[0].0, svg);
        assert_eq!(sink.hook_canvas.len(), 1);
        assert_eq!(sink.hook_canvas[0].0, cv);
        assert_eq!(sink.hook_iframe.len(), 1);
        assert_eq!(sink.hook_iframe[0].0, fr);
        assert_eq!(sink.hook_image.len(), 1);
        assert_eq!(sink.hook_image[0].0, pic);
        assert_eq!(sink.hook_image[0].2, "a.png");
        assert!(sink.images.is_empty(), "provider fallback must be skipped");
        assert!(sink.paths.is_empty(), "svg fallback must be skipped");
        assert!(!sink.parts.contains(&PaintPartKind::Image));
        assert!(!sink.parts.contains(&PaintPartKind::Svg));
        assert!(!sink.parts.contains(&PaintPartKind::Canvas));
        assert!(sink.parts.contains(&PaintPartKind::Iframe));
    }

    #[test]
    fn replaced_image_hook_declines_to_hash_str_fallback() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <img id='pic' src='a.png' width='40' height='20'>\
             </body></html>",
        );
        let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
        doc.element_mut(pic).unwrap().ensure_rare().replaced = Some(Box::new(ReplacedData::Image(
            wave_dom::element::ImageResourceState {
                src: "a.png".into(),
                natural_width: 40.0,
                natural_height: 20.0,
                loaded: true,
                dims_only: false,
                request_id: 0,
                failed: false,
            },
        )));
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        assert_eq!(sink.hook_image.len(), 1);
        assert_eq!(sink.hook_image[0].2, "a.png");
        assert!(sink
            .images
            .iter()
            .any(|(_, hash)| *hash == super::hash_str("a.png")));
        assert!(sink.parts.contains(&PaintPartKind::Image));
    }

    #[test]
    fn replaced_iframe_paints_under_iframe_part() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <iframe id='fr' width='40' height='20'></iframe>\
             </body></html>",
        );
        let fr = doc.query_selector(doc.root(), "#fr").unwrap().unwrap();
        doc.element_mut(fr).unwrap().ensure_rare().replaced =
            Some(Box::new(ReplacedData::Iframe {
                width: 40,
                height: 20,
            }));
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let mut resources = HashMap::new();
        resources.insert(fr, ReplacedResource::Iframe { image_hash: 333 });
        let provider = TestProvider { resources };
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document_with_resources(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
            Some(&provider),
        );
        let part_pos = index_of(&sink, "part_begin:Iframe").expect("iframe part");
        let image_pos = index_of(&sink, "image:333").expect("iframe image");
        let end_pos = sink.events[image_pos..]
            .iter()
            .position(|event| event == "part_end")
            .map(|offset| image_pos + offset)
            .expect("iframe part end");
        assert!(part_pos < image_pos && image_pos < end_pos);

        let mut fallback = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut fallback,
        );
        assert!(fallback.parts.contains(&PaintPartKind::Iframe));
        assert!(fallback.images.is_empty());
    }

    #[test]
    fn omit_background_controls_fallback_white_viewport_fill() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>html{background:rgb(255,0,0)}</style></head>\
             <body></body></html>",
        );
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        let white_pos = sink
            .fills
            .iter()
            .position(|(_, color)| *color == Rgba8::WHITE)
            .expect("white fallback fill");
        let red_pos = sink
            .fills
            .iter()
            .position(|(_, color)| *color == Rgba8::new(255, 0, 0, 255))
            .expect("red canvas background");
        assert_eq!(sink.fills[white_pos].0, viewport());
        assert!(
            white_pos < red_pos,
            "white fallback paints before canvas bg"
        );

        let mut builder = DisplayListBuilder::new();
        builder.set_omit_background(true);
        let mut omitted = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut omitted,
        );
        assert!(!omitted
            .fills
            .iter()
            .any(|(_, color)| *color == Rgba8::WHITE));
        assert!(omitted
            .fills
            .iter()
            .any(|(_, color)| *color == Rgba8::new(255, 0, 0, 255)));
    }

    #[test]
    fn ksc0_scene_flags_opaque_bg_following_omit_background() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:10px;height:10px'></div></body></html>",
        );
        let mut builder = DisplayListBuilder::new();
        let mut sink = Ksc0Sink::new(200, 200, false);
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        let bytes = sink.finish();
        let flags = u32::from_le_bytes(bytes[41..45].try_into().unwrap());
        assert_ne!(flags & (1 << 2), 0, "white fallback marks scene opaque");

        let mut builder = DisplayListBuilder::new();
        builder.set_omit_background(true);
        let mut sink = Ksc0Sink::new(200, 200, false);
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        let bytes = sink.finish();
        let flags = u32::from_le_bytes(bytes[41..45].try_into().unwrap());
        assert_eq!(flags & (1 << 2), 0, "omitted background stays transparent");
    }

    #[test]
    fn empty_cells_hide_suppresses_empty_cell_and_preserves_visible_content() {
        let red = Rgba8::new(255, 0, 0, 255);
        let green = Rgba8::new(0, 128, 0, 255);
        let sink = paint_html(
            "<!doctype html><html><head><style>\
             table{border-collapse:separate;empty-cells:hide}\
             td{width:20px;height:20px}\
             .e{background:rgb(255,0,0);border:2px solid rgb(255,0,0)}\
             .v{background:rgb(0,128,0);border:2px solid rgb(0,128,0)}\
             </style></head><body><table><tr>\
             <td class='e'> </td>\
             <td class='e'><span style='visibility:hidden'>x</span></td>\
             <td class='v'>&nbsp;</td>\
             </tr></table></body></html>",
            viewport(),
        );
        let indented = paint_html(
            "<!doctype html><style>table{border-collapse:separate;empty-cells:hide}\
             td{background:rgb(0,128,0)}</style><table><tr><td>\n        x</td></tr></table>",
            viewport(),
        );
        assert!(
            indented.fills.iter().any(|(_, c)| *c == green),
            "a cell with indented text is not empty"
        );
        assert!(
            !sink.fills.iter().any(|(_, c)| *c == red),
            "empty cells must suppress background and border: {:?}",
            sink.fills
        );
        assert!(
            sink.fills.iter().any(|(_, c)| *c == green),
            "cell with &nbsp; must still paint background"
        );
    }

    #[test]
    fn range_input_uses_accent_color_without_explicit_form_state() {
        let pink = Rgba8::new(255, 0, 128, 255);
        let sink = paint_html(
            "<!doctype html><html><body style='margin:0'>\
             <input type='range' value='50' style='accent-color:rgb(255,0,128);width:200px;height:24px'>\
             </body></html>",
            viewport(),
        );
        assert!(
            sink.fills.iter().any(|(_, c)| *c == pink),
            "range input must paint track/thumb with accent-color: {:?}",
            sink.fills
        );
    }

    #[test]
    fn svg_overflow_clips_hidden_and_img_but_not_visible_inline_svg() {
        struct SvgProvider([NodeId; 3]);
        impl PaintResourceProvider for SvgProvider {
            fn replaced(&self, node: NodeId) -> Option<ReplacedResource> {
                self.0.contains(&node).then(|| {
                    ReplacedResource::Svg(SvgResource {
                        commands: Vec::new(),
                        natural_width: 40.0,
                        natural_height: 40.0,
                    })
                })
            }
        }
        let (doc, layout) = layout_html(
            "<!doctype html><html><body style='margin:0'>\
             <img id='i' width='40' height='40' src='a.svg'>\
             <svg id='h' width='40' height='40' style='overflow:hidden'></svg>\
             <svg id='v' width='40' height='40' style='overflow:visible'></svg>\
             </body></html>",
        );
        let nodes = [
            doc.query_selector(doc.root(), "#i").unwrap().unwrap(),
            doc.query_selector(doc.root(), "#h").unwrap().unwrap(),
            doc.query_selector(doc.root(), "#v").unwrap().unwrap(),
        ];
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        let provider = SvgProvider(nodes);
        builder.paint_document_with_resources(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
            Some(&provider),
        );
        let rect_clips: Vec<PhysicalRect> = sink
            .clips
            .iter()
            .filter_map(|c| match c {
                ClipShape::Rect(r)
                    if (r.width - 40.0).abs() < 0.5 && (r.height - 40.0).abs() < 0.5 =>
                {
                    Some(*r)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            rect_clips.len(),
            2,
            "img SVG and overflow:hidden SVG clip to 40x40; overflow:visible SVG does not: {:?}",
            sink.clips
        );
    }

    #[test]
    fn column_rule_geometry() {
        let sink = paint_html(
            "<!doctype html><html><body style='margin:0'>\
             <div style='width:300px;height:50px;column-count:3;column-gap:10px;\
             column-rule:4px solid red'>\
             <div style='height:20px;break-inside:avoid'></div>\
             <div style='height:20px;break-inside:avoid'></div>\
             <div style='height:20px;break-inside:avoid'></div>\
             </div></body></html>",
            PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: 400.0,
                height: 200.0,
            },
        );
        let red = Rgba8::new(255, 0, 0, 255);
        let rules: Vec<PhysicalRect> = sink
            .fills
            .iter()
            .filter(|(_, color)| *color == red)
            .map(|(rect, _)| *rect)
            .collect();
        assert_eq!(
            rules.len(),
            2,
            "expected two column rules: {:?}",
            sink.fills
        );
        for (rule, expected_x) in rules.iter().zip([96.0_f32, 200.0_f32]) {
            assert!((rule.x - expected_x).abs() < 0.02, "rule x: {rule:?}");
            assert!((rule.width - 4.0).abs() < 0.01, "rule width: {rule:?}");
            assert!((rule.height - 50.0).abs() < 0.01, "rule height: {rule:?}");
            assert!(rule.y.abs() < 0.01, "rule y: {rule:?}");
        }
    }
}
