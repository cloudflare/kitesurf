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
pub mod style_extract;

use std::hash::{Hash, Hasher};

use wave_dom::element::{FormControlState, ReplacedData};
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{Fragment, FragmentTree};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};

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
}

/// Direct paint sink bypassing `anyrender` translation layers.
pub trait PaintSink {
    fn push_transform(&mut self, matrix: [f64; 6]);
    fn pop_transform(&mut self);
    fn push_clip(&mut self, clip: ClipShape);
    fn pop_clip(&mut self);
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
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
    ) -> stacking::StackingPlan {
        self.paint_document_with_resources(doc, fragments, scroll, viewport_clip, sink, None)
    }

    /// Paint with host-supplied resources for replaced elements and backgrounds.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_document_with_resources<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
    ) -> stacking::StackingPlan {
        let clip_radii = |id: wave_layout::FragmentId| {
            fragments
                .get(id)
                .and_then(|frag| frag.node_id)
                .and_then(|node| doc.computed_style(node))
                .map_or([0.0; 4], |cv| {
                    let rect = fragments
                        .get(id)
                        .map_or(PhysicalRect::default(), |frag| frag.border_rect);
                    style_extract::padding_clip_radii(&cv, rect)
                })
        };
        let plan =
            stacking::build_stacking_plan_with_radii(fragments, scroll, viewport_clip, &clip_radii);
        if let Some(root) = fragments.root() {
            let root_scroll = scroll.get(root);
            sink.set_viewport_scroll(root_scroll.x, root_scroll.y);
        }
        let canvas = canvas_background(doc, viewport_clip, resources);
        if let Some((node, layers)) = &canvas {
            if !layers.is_empty() {
                backgrounds_text::paint_backgrounds(
                    sink,
                    Some(*node),
                    viewport_clip,
                    [borders_shadows::CornerRadius::ZERO; 4],
                    viewport_clip,
                    layers,
                );
            }
        }
        let propagated_node = canvas.as_ref().map(|(node, _)| *node);
        self.glyph_scratch.clear();
        let mut layer_budget = self.max_layers;
        let mut scopes: Vec<(wave_layout::FragmentId, ActiveScope)> = Vec::new();
        for entry in &plan.entries {
            while let Some((scope_id, _)) = scopes.last() {
                if is_descendant_or_self(fragments, entry.fragment_id, *scope_id) {
                    break;
                }
                if let Some((_, ActiveScope::Applied(guard))) = scopes.pop() {
                    effects_replaced::pop_effects(sink, guard, &mut layer_budget);
                }
            }
            let Some(frag) = fragments.get(entry.fragment_id) else {
                continue;
            };
            let suppressed = scopes
                .iter()
                .any(|(_, scope)| matches!(scope, ActiveScope::Suppressed));
            let style = frag.node_id.and_then(|nid| doc.computed_style(nid));
            if !suppressed
                && frag.is_stacking_context()
                && scopes.last().map(|(id, _)| *id) != Some(entry.fragment_id)
            {
                let scope = if let Some(cv) = style.as_deref() {
                    let spec =
                        style_extract::extract_effect_spec(cv, fragments, frag, entry.abs_origin);
                    let singular = spec
                        .transform
                        .is_some_and(style_extract::transform_is_singular);
                    if spec.opacity <= 0.0 || singular {
                        ActiveScope::Suppressed
                    } else {
                        ActiveScope::Applied(effects_replaced::push_effects(
                            sink,
                            &spec,
                            &mut layer_budget,
                        ))
                    }
                } else {
                    ActiveScope::Applied(effects_replaced::ActiveEffectGuard::default())
                };
                scopes.push((entry.fragment_id, scope));
            }
            if suppressed || matches!(scopes.last(), Some((_, ActiveScope::Suppressed))) {
                continue;
            }
            let bounds = PhysicalRect {
                x: entry.abs_origin.x,
                y: entry.abs_origin.y,
                width: frag.border_rect.width,
                height: frag.border_rect.height,
            };
            let clip = entry.clip_rect.unwrap_or(viewport_clip);
            let pushed_clip = entry.clip_rect.is_some();
            if let Some(c) = entry.clip_rect {
                let shape = if entry.clip_radii.iter().any(|&r| r > 0.0) {
                    ClipShape::RoundedRect {
                        rect: c,
                        radii: entry.clip_radii,
                    }
                } else {
                    ClipShape::Rect(c)
                };
                sink.push_clip(shape);
            }
            paint_fragment_entry(
                sink,
                doc,
                fragments,
                frag,
                entry,
                bounds,
                clip,
                style.as_deref(),
                propagated_node,
                resources,
                &mut self.glyph_scratch,
            );
            if pushed_clip {
                sink.pop_clip();
            }
        }
        while let Some((_, scope)) = scopes.pop() {
            if let ActiveScope::Applied(guard) = scope {
                effects_replaced::pop_effects(sink, guard, &mut layer_budget);
            }
        }
        plan
    }

    /// Release transient paint scratch state.
    pub fn release_scratch(&mut self) {
        self.glyph_scratch = Vec::new();
    }
}

enum ActiveScope {
    Applied(effects_replaced::ActiveEffectGuard),
    Suppressed,
}

fn is_descendant_or_self(
    tree: &FragmentTree,
    node: wave_layout::FragmentId,
    ancestor: wave_layout::FragmentId,
) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if id == ancestor {
            return true;
        }
        current = tree.get(id).and_then(|frag| frag.parent);
    }
    false
}

fn element_child(doc: &Document, parent: NodeId, name: &str) -> Option<NodeId> {
    let mut child = doc.links(parent).and_then(|links| links.first_child);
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

fn canvas_background(
    doc: &Document,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<(NodeId, Vec<backgrounds_text::BackgroundLayer>)> {
    let html = element_child(doc, doc.root(), "html")?;
    if let Some(cv) = doc.computed_style(html) {
        if style_extract::has_background(&cv) {
            let layers = style_extract::extract_background_layers(
                &cv,
                Some(html),
                viewport_clip,
                viewport_clip,
                viewport_clip,
                [borders_shadows::CornerRadius::ZERO; 4],
                PhysicalEdges::default(),
                PhysicalEdges::default(),
                resources,
            );
            return Some((html, layers));
        }
    }
    let body = element_child(doc, html, "body")?;
    let cv = doc.computed_style(body)?;
    if !style_extract::has_background(&cv) {
        return None;
    }
    let layers = style_extract::extract_background_layers(
        &cv,
        Some(body),
        viewport_clip,
        viewport_clip,
        viewport_clip,
        [borders_shadows::CornerRadius::ZERO; 4],
        PhysicalEdges::default(),
        PhysicalEdges::default(),
        resources,
    );
    Some((body, layers))
}

#[allow(clippy::too_many_arguments)]
fn paint_fragment_entry<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    fragments: &FragmentTree,
    frag: &Fragment,
    entry: &stacking::PaintEntry,
    bounds: PhysicalRect,
    viewport_clip: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    propagated_node: Option<NodeId>,
    resources: Option<&dyn PaintResourceProvider>,
    glyph_scratch: &mut Vec<PaintGlyph>,
) {
    let hidden = frag.visibility_hidden()
        || style.is_some_and(|cv| {
            !matches!(
                cv.get_inherited_box().visibility,
                style::values::computed::Visibility::Visible
            )
        });
    let text_color = style.map_or(Rgba8::BLACK, |cv| {
        style_extract::absolute_to_rgba8(&style_extract::current_color(cv))
    });
    if entry.phase == stacking::PaintPhase::ForegroundAndLines {
        if !fragments.lines_for(frag).is_empty() {
            let ctx = backgrounds_text::LinePaintContext {
                doc: Some(doc),
                frag_node: frag.node_id,
                abs_origin: entry.abs_origin,
                text_color,
                opacity: 1.0,
                decoration: None,
                viewport_clip,
                provider: resources,
                fragment_hidden: hidden,
            };
            backgrounds_text::paint_line_boxes_with_context(
                sink,
                fragments,
                frag,
                &ctx,
                glyph_scratch,
            );
        }
        return;
    }
    if hidden {
        return;
    }
    let radii = style.map_or([borders_shadows::CornerRadius::ZERO; 4], |cv| {
        style_extract::border_radii(cv, bounds)
    });
    let circular_radii = borders_shadows::shadow_radii(radii);
    let shadows = style.map_or_else(Vec::new, |cv| {
        style_extract::extract_box_shadows(cv, bounds, radii)
    });
    let outset: Vec<_> = shadows.iter().copied().filter(|s| !s.inset).collect();
    if !outset.is_empty() {
        borders_shadows::paint_box_shadows(
            sink,
            bounds,
            circular_radii,
            borders_shadows::CornerShape::Round,
            &outset,
        );
    }
    if let Some(cv) = style {
        if frag.node_id != propagated_node {
            let padding_local = frag.padding_rect(fragments);
            let content_local = frag.content_rect(fragments);
            let padding_abs = local_to_abs(padding_local, frag.border_rect, entry.abs_origin);
            let content_abs = local_to_abs(content_local, frag.border_rect, entry.abs_origin);
            let layers = style_extract::extract_background_layers(
                cv,
                frag.node_id,
                bounds,
                padding_abs,
                content_abs,
                radii,
                frag.border(fragments),
                frag.padding(fragments),
                resources,
            );
            if !layers.is_empty() {
                backgrounds_text::paint_backgrounds(
                    sink,
                    frag.node_id,
                    bounds,
                    radii,
                    viewport_clip,
                    &layers,
                );
            }
        }
    }
    let inset: Vec<_> = shadows.iter().copied().filter(|s| s.inset).collect();
    if !inset.is_empty() {
        borders_shadows::paint_box_shadows(
            sink,
            bounds,
            circular_radii,
            borders_shadows::CornerShape::Round,
            &inset,
        );
    }
    if let Some(cv) = style {
        let border_widths = frag.border(fragments);
        let has_border = border_widths.top > 0.0
            || border_widths.right > 0.0
            || border_widths.bottom > 0.0
            || border_widths.left > 0.0;
        if has_border {
            let spec = style_extract::extract_border_spec(cv, border_widths, bounds);
            if let Some(node) = frag.node_id {
                sink.begin_part(node, PaintPartKind::Border);
            }
            borders_shadows::paint_borders(sink, bounds, &spec);
            if frag.node_id.is_some() {
                sink.end_part();
            }
        }
        if let Some(outline) = style_extract::extract_outline(cv) {
            borders_shadows::paint_outline(
                sink,
                bounds,
                radii,
                outline.width,
                outline.offset,
                outline.style,
                outline.color,
            );
        }
    }
    paint_replaced_content(
        sink,
        doc,
        fragments,
        frag,
        entry.abs_origin,
        bounds,
        style,
        resources,
    );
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
}

fn hash_str(value: &str) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish()
}

#[allow(clippy::too_many_arguments)]
fn paint_replaced_content<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    fragments: &FragmentTree,
    frag: &Fragment,
    abs_origin: PhysicalPoint,
    bounds: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    resources: Option<&dyn PaintResourceProvider>,
) {
    let Some(node) = frag.node_id else {
        return;
    };
    let content_local = frag.content_rect(fragments);
    let content_box = local_to_abs(content_local, frag.border_rect, abs_origin);
    let resource = resources.and_then(|provider| provider.replaced(node));
    let replaced = doc.element(node).and_then(|el| el.replaced());
    let fit = style.map_or(effects_replaced::ObjectFit::Fill, |cv| {
        style_extract::object_fit(cv)
    });
    if let Some(resource) = resource {
        match resource {
            ReplacedResource::Image(image) => {
                let fit = image.object_fit.unwrap_or(fit);
                effects_replaced::paint_replaced_image(
                    sink,
                    Some(node),
                    content_box,
                    image.natural_width,
                    image.natural_height,
                    fit,
                    image.image_hash,
                );
            }
            ReplacedResource::Svg(svg) => {
                paint_svg_resource(sink, node, content_box, &svg);
            }
            ReplacedResource::Canvas(canvas) => {
                sink.begin_part(node, PaintPartKind::Canvas);
                sink.draw_image_ref(content_box, canvas.image_hash);
                sink.end_part();
            }
        }
        return;
    }
    match replaced {
        Some(ReplacedData::Image(state)) => {
            let natural_w = state.natural_width as f32;
            let natural_h = state.natural_height as f32;
            let (w, h) = if natural_w > 0.0 && natural_h > 0.0 {
                (natural_w, natural_h)
            } else {
                (content_box.width, content_box.height)
            };
            effects_replaced::paint_replaced_image(
                sink,
                Some(node),
                content_box,
                w,
                h,
                fit,
                hash_str(&state.src),
            );
        }
        Some(ReplacedData::FormControl(state)) => {
            let accent = style.map_or(Rgba8::new(0, 95, 204, 255), style_extract::accent_color);
            let spec = form_control_spec(state, accent);
            backgrounds_text::paint_form_control(sink, Some(node), bounds, &spec);
        }
        _ => {}
    }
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

fn form_control_spec(
    state: &FormControlState,
    accent: Rgba8,
) -> backgrounds_text::FormControlPaintSpec {
    use backgrounds_text::FormControlPaintSpec as Spec;
    match state {
        FormControlState::TextInput {
            value,
            placeholder,
            is_password,
            ..
        } => {
            let text = if *is_password {
                "*".repeat(value.chars().count())
            } else {
                value.clone()
            };
            Spec::TextField {
                is_placeholder: value.is_empty(),
                text,
                placeholder: placeholder.clone(),
                accent,
            }
        }
        FormControlState::TextArea {
            value, placeholder, ..
        } => Spec::TextField {
            is_placeholder: value.is_empty(),
            text: value.clone(),
            placeholder: placeholder.clone(),
            accent,
        },
        FormControlState::Checkbox { checked, .. } => Spec::Checkbox {
            checked: *checked,
            accent,
        },
        FormControlState::Radio { checked } => Spec::Radio {
            checked: *checked,
            accent,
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
            Spec::Range { fraction, accent }
        }
        FormControlState::Select { label, .. } | FormControlState::Button { label } => {
            Spec::Select {
                label: label.clone(),
                accent,
            }
        }
    }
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
    use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
    use wave_layout::LayoutEngine;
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
        clips: Vec<ClipShape>,
        transforms: Vec<[f64; 6]>,
        scroll: (f32, f32),
        images: Vec<(PhysicalRect, u64)>,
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
        fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, _clip: Option<ClipShape>) {
            self.layers.push((blend, alpha));
            self.events.push(format!("layer:{alpha}"));
        }
        fn pop_layer(&mut self) {
            self.events.push("/layer".into());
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
        assert!(zero.fills.is_empty());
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
        assert!(sink.parts.contains(&PaintPartKind::FormControl));
    }
}
