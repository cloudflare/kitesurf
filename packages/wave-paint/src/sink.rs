// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paint sink, resource provider and paint operation types.
use wave_dom::NodeId;
use wave_layout::box_tree::PseudoSource;
use wave_layout::geometry::PhysicalRect;

use crate::borders_shadows;
use crate::effects_replaced;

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
