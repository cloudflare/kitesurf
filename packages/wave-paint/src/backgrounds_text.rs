// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Viewport-clipped backgrounds, line-box text, and form control painting.

use crate::borders_shadows::{build_contour_path_elliptical, CornerRadius};
use crate::effects_replaced::{pop_effects, push_effects, EffectLayerSpec};
use crate::style_extract::{
    absolute_to_rgba8, border_radii, computed_border_widths, extract_background_clip_text_layers,
    extract_background_layers_with_viewport, extract_border_spec, extract_text_decoration,
    extract_text_shadows, resolve_element_node, text_run_font,
};
use crate::{
    BlendModeKind, ClipShape, FilterOp, GlyphRunStyle, GradientSpace, GradientStop, PaintGlyph,
    PaintGlyphRun, PaintPartKind, PaintResourceProvider, PaintSink, Rgba8,
};
use wave_text::fonts::FontStyle;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{Fragment, FragmentTree, LineBox, LineItem};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};

/// Hard per-axis tile cap for repeating background images.
pub const MAX_TILES_PER_AXIS: usize = 512;

/// Hard total tile cap across both axes for backgrounds and gradients.
pub const MAX_TOTAL_TILES: usize = 32_768;

/// Hard cap on `tiles * stops` emitted for one tiled gradient layer.
pub const MAX_GRADIENT_TILE_STOPS: usize = 65_536;

/// Paint-work units one metered scene may spend on repeated SVG background tiles.
pub const PAINT_WORK_BUDGET: u64 = 4096 * 128;

const BORDER_WIDTH: f32 = 1.0;
const CONTROL_INSET: f32 = 0.25;
const DEFAULT_THICKNESS: f32 = 1.0;
const MAX_DECORATION_SEGMENTS: usize = 4096;

/// One background layer painted inside an element border box.
#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum BackgroundLayer {
    Solid { color: Rgba8, clip: Option<ClipShape> },
    LinearGradient { rect: PhysicalRect, angle_deg: f32, stops: Vec<GradientStop>, space: GradientSpace, repeating: bool, repeat: [bool; 2], clip: Option<ClipShape> },
    RadialGradient { rect: PhysicalRect, center: [f32; 2], radii: [f32; 2], stops: Vec<GradientStop>, space: GradientSpace, repeating: bool, repeat: [bool; 2], clip: Option<ClipShape> },
    ConicGradient { rect: PhysicalRect, center: [f32; 2], angle_deg: f32, stops: Vec<GradientStop>, space: GradientSpace, repeating: bool, repeat: [bool; 2], clip: Option<ClipShape> },
    TiledImage {
        image_hash: u64,
        tile_size: PhysicalSize,
        tile_position: PhysicalPoint,
        repeat_x: bool,
        repeat_y: bool,
        clip: Option<ClipShape>,
        /// Node-visit cost of one SVG tile, or `None` for raster and unmetered layers.
        work: Option<u64>,
    },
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

/// Resolved text-shadow draw parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextShadowSpec {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub color: Rgba8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum DecorationStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DecorationRun {
    spec: TextDecorationSpec,
    style: DecorationStyle,
}

#[derive(Clone, Debug, PartialEq)]
struct DecorationList {
    inline: [Option<DecorationRun>; 2],
    spill: Vec<DecorationRun>,
}

impl DecorationList {
    fn new() -> Self {
        Self {
            inline: [None, None],
            spill: Vec::new(),
        }
    }

    fn push(&mut self, run: DecorationRun) {
        if let Some(slot) = self.inline.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(run);
        } else {
            self.spill.push(run);
        }
    }

    fn is_empty(&self) -> bool {
        self.inline.iter().all(Option::is_none) && self.spill.is_empty()
    }

    fn iter(&self) -> impl DoubleEndedIterator<Item = &DecorationRun> {
        self.inline.iter().flatten().chain(self.spill.iter())
    }

    fn any_flags(&self) -> bool {
        self.iter().any(|run| run.spec.flags != 0)
    }
}

fn decoration_style(kind: style::values::computed::TextDecorationStyle) -> DecorationStyle {
    use style::values::computed::TextDecorationStyle as Style;
    match kind {
        Style::Dotted => DecorationStyle::Dotted,
        Style::Dashed => DecorationStyle::Dashed,
        Style::Double => DecorationStyle::Double,
        Style::Wavy => DecorationStyle::Wavy,
        Style::Solid | Style::None => DecorationStyle::Solid,
    }
}

/// Caret placement inside a focused text field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaretPaint {
    pub offset: usize,
    pub color: Rgba8,
}

/// Semantic form control appearance and text payload.
#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum FormControlPaintSpec {
    TextField { text: String, placeholder: String, is_placeholder: bool, accent: Rgba8, text_color: Rgba8, placeholder_color: Rgba8, caret: Option<CaretPaint> },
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

fn clip_bounds(clip: &ClipShape) -> PhysicalRect {
    match clip {
        ClipShape::Rect(rect) => *rect,
        ClipShape::RoundedRect { rect, .. } => *rect,
        ClipShape::RoundedRectElliptical { rect, .. } => *rect,
        ClipShape::Path(path) => {
            let bounds = kurbo::Shape::bounding_box(path);
            rect(
                bounds.x0 as f32,
                bounds.y0 as f32,
                (bounds.x1 - bounds.x0) as f32,
                (bounds.y1 - bounds.y0) as f32,
            )
        }
    }
}

fn intersect_rects(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn fill_rounded_shape<S: PaintSink>(
    sink: &mut S,
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    color: Rgba8,
) {
    if radii.iter().all(|r| r.is_zero()) {
        sink.fill_rect(rect, color);
        return;
    }
    if radii.iter().all(|r| (r.rx - r.ry).abs() <= f32::EPSILON) {
        sink.fill_rounded_rect(rect, radii.map(|r| r.rx.max(0.0)), color);
        return;
    }
    let path =
        build_contour_path_elliptical(rect, radii, crate::borders_shadows::CornerShape::Round);
    sink.fill_path(&path, color);
}

/// Paint clipped background layers for `node` without a work meter.
pub fn paint_backgrounds<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    viewport_clip: PhysicalRect,
    layers: &[BackgroundLayer],
) {
    let mut work_budget = None;
    paint_backgrounds_bounded(
        sink,
        node,
        border_rect,
        radii,
        viewport_clip,
        layers,
        &mut work_budget,
    );
}

/// Paint clipped background layers, charging repeated SVG tiles against `work_budget`.
#[allow(clippy::too_many_arguments)]
pub fn paint_backgrounds_bounded<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    viewport_clip: PhysicalRect,
    layers: &[BackgroundLayer],
    work_budget: &mut Option<u64>,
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
                BackgroundLayer::Solid { color, clip } => {
                    if let Some(ClipShape::Path(path)) = clip {
                        sink.fill_path(path, *color);
                        continue;
                    }
                    if clip.is_some() {
                        sink.push_clip(clip.clone().expect("clip checked"));
                    }
                    fill_rounded_shape(sink, border_rect, radii, *color);
                    if clip.is_some() {
                        sink.pop_clip();
                    }
                }
                BackgroundLayer::LinearGradient {
                    rect: layer_rect,
                    angle_deg,
                    stops,
                    space,
                    repeating,
                    repeat,
                    clip,
                } => {
                    sink.set_gradient_space(*space);
                    paint_gradient_tiles(
                        sink,
                        border_rect,
                        viewport_clip,
                        clip,
                        *layer_rect,
                        *repeat,
                        gradient_tile_cap(stops.len()),
                        |sink, tile_rect, _, _| {
                            let (start, end) = linear_gradient_endpoints(tile_rect, *angle_deg);
                            if *repeating {
                                sink.draw_linear_gradient_repeating(tile_rect, start, end, stops);
                            } else {
                                sink.draw_linear_gradient(tile_rect, start, end, stops);
                            }
                        },
                    );
                }
                BackgroundLayer::RadialGradient {
                    rect: layer_rect,
                    center,
                    radii: layer_radii,
                    stops,
                    space,
                    repeating,
                    repeat,
                    clip,
                } => {
                    sink.set_gradient_space(*space);
                    paint_gradient_tiles(
                        sink,
                        border_rect,
                        viewport_clip,
                        clip,
                        *layer_rect,
                        *repeat,
                        gradient_tile_cap(stops.len()),
                        |sink, tile_rect, dx, dy| {
                            let shifted = [center[0] + dx, center[1] + dy];
                            if *repeating {
                                sink.draw_radial_gradient_repeating(
                                    tile_rect,
                                    shifted,
                                    *layer_radii,
                                    stops,
                                );
                            } else {
                                sink.draw_radial_gradient(tile_rect, shifted, *layer_radii, stops);
                            }
                        },
                    );
                }
                BackgroundLayer::ConicGradient {
                    rect: layer_rect,
                    center,
                    angle_deg,
                    stops,
                    space,
                    repeating,
                    repeat,
                    clip,
                } => {
                    sink.set_gradient_space(*space);
                    paint_gradient_tiles(
                        sink,
                        border_rect,
                        viewport_clip,
                        clip,
                        *layer_rect,
                        *repeat,
                        gradient_tile_cap(stops.len()),
                        |sink, tile_rect, dx, dy| {
                            let shifted = [center[0] + dx, center[1] + dy];
                            if *repeating {
                                sink.draw_conic_gradient_repeating(
                                    tile_rect, shifted, *angle_deg, stops,
                                );
                            } else {
                                sink.draw_conic_gradient(tile_rect, shifted, *angle_deg, stops);
                            }
                        },
                    );
                }
                BackgroundLayer::TiledImage {
                    image_hash,
                    tile_size,
                    tile_position,
                    repeat_x,
                    repeat_y,
                    clip,
                    work,
                } => {
                    let clip_rect = clip.as_ref().map_or(border_rect, clip_bounds);
                    let visible_clip = intersect_rects(clip_rect, viewport_clip);
                    if visible_clip.width <= 0.0 || visible_clip.height <= 0.0 {
                        continue;
                    }
                    let pushed = match clip {
                        Some(clip) => {
                            sink.push_clip(clip.clone());
                            true
                        }
                        None => {
                            sink.push_clip(ClipShape::Rect(visible_clip));
                            true
                        }
                    };
                    paint_tiled_image(
                        sink,
                        *tile_position,
                        visible_clip,
                        *image_hash,
                        *tile_size,
                        [*repeat_x, *repeat_y],
                        *work,
                        work_budget,
                    );
                    if pushed {
                        sink.pop_clip();
                    }
                }
            }
        }
    }
    if node.is_some() {
        sink.end_part();
    }
}

fn gradient_tile_cap(stops_len: usize) -> usize {
    MAX_TOTAL_TILES.min(MAX_GRADIENT_TILE_STOPS / stops_len.max(1))
}

#[allow(clippy::too_many_arguments)]
fn paint_gradient_tiles<S: PaintSink>(
    sink: &mut S,
    border_rect: PhysicalRect,
    viewport_clip: PhysicalRect,
    clip: &Option<ClipShape>,
    tile_rect: PhysicalRect,
    repeat: [bool; 2],
    max_tiles: usize,
    mut draw: impl FnMut(&mut S, PhysicalRect, f32, f32),
) {
    let clip_rect = clip.as_ref().map_or(border_rect, clip_bounds);
    let visible = intersect_rects(clip_rect, viewport_clip);
    if visible.width <= 0.0 || visible.height <= 0.0 {
        return;
    }
    if let Some(clip) = clip {
        sink.push_clip(clip.clone());
    }
    let tile_size = PhysicalSize {
        width: tile_rect.width,
        height: tile_rect.height,
    };
    let tile_position = PhysicalPoint {
        x: tile_rect.x,
        y: tile_rect.y,
    };
    if let Some(grid) = tile_grid(tile_position, tile_size, visible, repeat, max_tiles) {
        for_each_tile(grid, tile_position, tile_size, |tile, dx, dy| {
            draw(sink, tile, dx, dy);
        });
    }
    if clip.is_some() {
        sink.pop_clip();
    }
}

struct TileGrid {
    col_start: i64,
    col_count: u32,
    row_start: i64,
    row_count: u32,
    total: usize,
}

fn tile_grid(
    tile_position: PhysicalPoint,
    tile: PhysicalSize,
    visible: PhysicalRect,
    repeat: [bool; 2],
    max_tiles: usize,
) -> Option<TileGrid> {
    let (vx0, vx1) = (visible.x, visible.x + visible.width);
    let (vy0, vy1) = (visible.y, visible.y + visible.height);
    let (col_start, col_count) = tile_axis_range(tile_position.x, tile.width, vx0, vx1, repeat[0])?;
    let (row_start, row_count) =
        tile_axis_range(tile_position.y, tile.height, vy0, vy1, repeat[1])?;
    let total = (col_count as usize)
        .saturating_mul(row_count as usize)
        .min(max_tiles);
    (total > 0).then_some(TileGrid {
        col_start,
        col_count,
        row_start,
        row_count,
        total,
    })
}

fn for_each_tile(
    grid: TileGrid,
    tile_position: PhysicalPoint,
    tile: PhysicalSize,
    mut f: impl FnMut(PhysicalRect, f32, f32),
) {
    let mut drawn = 0usize;
    'outer: for column in 0..grid.col_count {
        let dx = (grid.col_start + i64::from(column)) as f32 * tile.width;
        for row in 0..grid.row_count {
            if drawn >= grid.total {
                break 'outer;
            }
            let dy = (grid.row_start + i64::from(row)) as f32 * tile.height;
            f(
                rect(
                    tile_position.x + dx,
                    tile_position.y + dy,
                    tile.width,
                    tile.height,
                ),
                dx,
                dy,
            );
            drawn += 1;
        }
    }
}

fn paint_tiled_image<S: PaintSink>(
    sink: &mut S,
    tile_position: PhysicalPoint,
    visible: PhysicalRect,
    image_hash: u64,
    tile: PhysicalSize,
    repeat: [bool; 2],
    work: Option<u64>,
    work_budget: &mut Option<u64>,
) {
    let Some(grid) = tile_grid(tile_position, tile, visible, repeat, MAX_TOTAL_TILES) else {
        return;
    };
    if let Some(work) = work {
        let tiles = u64::from(grid.col_count).saturating_mul(u64::from(grid.row_count));
        if tiles == 0 {
            return;
        }
        let affordable = work_budget.map_or(u64::MAX, |left| left / tiles);
        if work > affordable {
            if let Some(left) = work_budget.as_mut() {
                *left = left.saturating_sub(work);
            }
            return;
        }
        let cost = tiles.saturating_mul(work);
        if let Some(left) = work_budget.as_mut() {
            if cost > *left {
                return;
            }
            *left -= cost;
        }
    }
    for_each_tile(grid, tile_position, tile, |tile_rect, _, _| {
        sink.draw_image_ref(tile_rect, image_hash);
    });
}

fn tile_axis_range(
    origin: f32,
    tile: f32,
    start: f32,
    end: f32,
    repeat: bool,
) -> Option<(i64, u32)> {
    let finite = origin.is_finite() && tile.is_finite() && start.is_finite() && end.is_finite();
    if !finite || tile <= 0.0 || end <= start {
        return None;
    }
    if !repeat {
        return (origin + tile > start && origin < end).then_some((0, 1));
    }
    let start_f = ((start - origin) / tile).floor();
    if !start_f.is_finite() || start_f.abs() >= i64::MAX as f32 / 2.0 {
        return None;
    }
    let start_index = start_f as i64;
    let first = origin + start_index as f32 * tile;
    if first >= end {
        return None;
    }
    let count = ((end - first) / tile).ceil();
    let count = count.clamp(1.0, MAX_TILES_PER_AXIS as f32);
    Some((start_index, count as u32))
}

/// Compute CSS linear-gradient endpoints for an angle in degrees.
pub fn linear_gradient_endpoints(rect: PhysicalRect, angle_deg: f32) -> ([f32; 2], [f32; 2]) {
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

/// Context for painting line boxes, carrying the document for per-run styles.
pub struct LinePaintContext<'a> {
    pub doc: Option<&'a Document>,
    pub frag_node: Option<NodeId>,
    pub abs_origin: PhysicalPoint,
    pub text_color: Rgba8,
    pub opacity: f32,
    pub decoration: Option<TextDecorationSpec>,
    pub viewport_clip: PhysicalRect,
    pub provider: Option<&'a dyn PaintResourceProvider>,
    pub fragment_hidden: bool,
}

/// Paint line-box text, inline decorations, and text decorations for `frag`.
#[allow(clippy::too_many_arguments)]
pub fn paint_line_boxes<S: PaintSink>(
    sink: &mut S,
    tree: &FragmentTree,
    frag: &Fragment,
    abs_origin: PhysicalPoint,
    text_color: Rgba8,
    opacity: f32,
    decoration: Option<TextDecorationSpec>,
    glyph_scratch: &mut Vec<PaintGlyph>,
) {
    let ctx = LinePaintContext {
        doc: None,
        frag_node: frag.node_id,
        abs_origin,
        text_color,
        opacity,
        decoration,
        viewport_clip: rect(-1.0e7, -1.0e7, 2.0e7, 2.0e7),
        provider: None,
        fragment_hidden: false,
    };
    let mut layer_budget = crate::DEFAULT_MAX_LAYERS as usize;
    paint_line_boxes_with_context(sink, tree, frag, &ctx, &mut layer_budget, glyph_scratch);
}

/// Paint line boxes with document-backed per-run colors, decorations, and spans.
fn dom_depth(doc: &Document, node: NodeId) -> usize {
    let mut depth = 0usize;
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        depth += 1;
        current = doc.links(id).and_then(|links| links.parent);
    }
    depth
}

pub fn paint_line_boxes_with_context<S: PaintSink>(
    sink: &mut S,
    tree: &FragmentTree,
    frag: &Fragment,
    ctx: &LinePaintContext<'_>,
    layer_budget: &mut usize,
    glyph_scratch: &mut Vec<PaintGlyph>,
) {
    let opacity = ctx.opacity.clamp(0.0, 1.0);
    let mut decorations: Vec<(usize, usize)> = Vec::new();
    for line in tree.lines_for(frag) {
        let items = tree.line_items(line);
        decorations.clear();
        for (index, item) in items.iter().enumerate() {
            if let LineItem::InlineBoxDecoration { node_id, .. } = item {
                let depth = ctx
                    .doc
                    .and_then(|doc| node_id.map(|node| dom_depth(doc, node)))
                    .unwrap_or(0);
                decorations.push((depth, index));
            }
        }
        decorations.sort_unstable_by_key(|&(depth, index)| (depth, index));
        for &(_, index) in &decorations {
            if let LineItem::InlineBoxDecoration {
                rect: local,
                margin_offset_x,
                opacity: item_opacity,
                node_id,
            } = &items[index]
            {
                let target = decoration_target(ctx, *local, *margin_offset_x);
                let effects = (*node_id).map_or_else(Vec::new, |id| {
                    inline_effect_specs(ctx, items, line, id, Some(id), Some(target), None)
                });
                let ancestor_opacity = inline_ancestor_opacity(ctx, *node_id);
                let alpha = (*item_opacity * ancestor_opacity * opacity).clamp(0.0, 1.0);
                paint_with_inline_effects(sink, &effects, layer_budget, |sink| {
                    paint_inline_decoration(sink, ctx, *node_id, *local, *margin_offset_x, alpha);
                });
            }
        }
        for item in items {
            if matches!(item, LineItem::TextRun { .. }) {
                if let Some(style) = resolve_text_run_style(ctx, item) {
                    let effects = text_run_effects(ctx, items, line, item);
                    paint_with_inline_effects(sink, &effects, layer_budget, |sink| {
                        paint_text_run(
                            sink,
                            tree,
                            frag,
                            items,
                            line,
                            item,
                            ctx,
                            style,
                            glyph_scratch,
                        );
                    });
                }
            }
        }
    }
}

fn decoration_target(
    ctx: &LinePaintContext<'_>,
    local: PhysicalRect,
    margin_offset_x: f32,
) -> PhysicalRect {
    let x = ctx.abs_origin.x + local.x + margin_offset_x;
    rect(x, ctx.abs_origin.y + local.y, local.width, local.height)
}

fn text_run_effects(
    ctx: &LinePaintContext<'_>,
    items: &[LineItem],
    line: &LineBox,
    item: &LineItem,
) -> Vec<EffectLayerSpec> {
    let LineItem::TextRun {
        node_id: Some(node),
        ..
    } = item
    else {
        return Vec::new();
    };
    let run_rect = text_run_rect(ctx, line, item);
    inline_effect_specs(ctx, items, line, *node, None, None, Some(run_rect))
}

fn text_run_rect(ctx: &LinePaintContext<'_>, line: &LineBox, item: &LineItem) -> PhysicalRect {
    let LineItem::TextRun {
        x,
        width,
        font_size_px,
        ..
    } = item
    else {
        return rect(0.0, 0.0, 0.0, 0.0);
    };
    let height = positive_or(*font_size_px, line.rect.height);
    let top = ctx.abs_origin.y + line.rect.y + line.baseline - height * 0.8;
    rect(ctx.abs_origin.x + *x, top, width.max(0.0), height)
}

fn inline_decoration_rect(
    items: &[LineItem],
    node: NodeId,
    abs_origin: PhysicalPoint,
) -> Option<PhysicalRect> {
    for item in items {
        if let LineItem::InlineBoxDecoration {
            node_id: Some(id),
            rect: local,
            margin_offset_x,
            ..
        } = item
        {
            if *id == node {
                return Some(rect(
                    abs_origin.x + local.x + margin_offset_x,
                    abs_origin.y + local.y,
                    local.width,
                    local.height,
                ));
            }
        }
    }
    None
}

fn line_bounds(ctx: &LinePaintContext<'_>, line: &LineBox) -> Option<PhysicalRect> {
    if line.rect.width <= 0.0 || line.rect.height <= 0.0 {
        return None;
    }
    Some(rect(
        ctx.abs_origin.x + line.rect.x,
        ctx.abs_origin.y + line.rect.y,
        line.rect.width,
        line.rect.height,
    ))
}

fn inline_ancestor_opacity(ctx: &LinePaintContext<'_>, node_id: Option<NodeId>) -> f32 {
    let (Some(doc), Some(node_id)) = (ctx.doc, node_id) else {
        return 1.0;
    };
    let root = doc.root();
    let mut current = doc.links(node_id).and_then(|links| links.parent);
    let mut opacity = 1.0_f32;
    while let Some(id) = current {
        if id == root || Some(id) == ctx.frag_node {
            break;
        }
        let Some((value, boundary)) = doc.with_computed_style(id, |cv| {
            (
                cv.get_effects().opacity.clamp(0.0, 1.0),
                is_decoration_boundary(cv, doc, id),
            )
        }) else {
            break;
        };
        opacity *= value;
        if boundary {
            break;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    opacity.clamp(0.0, 1.0)
}

fn inline_element_has_effects(cv: &style::properties::ComputedValues) -> bool {
    use style::values::computed::basic_shape::ClipPath;
    use style::values::computed::{Blend, Isolation};
    let effects = cv.get_effects();
    !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
        || effects.mix_blend_mode != Blend::Normal
        || matches!(cv.get_box().isolation, Isolation::Isolate)
        || !matches!(cv.get_svg().clip_path, ClipPath::None)
}

fn is_inline_level_style(cv: &style::properties::ComputedValues) -> bool {
    use style::values::specified::box_::DisplayOutside;
    let display = cv.get_box().display;
    !display.is_none() && !display.is_contents() && display.outside() == DisplayOutside::Inline
}

enum InlineEffectStep {
    Stop,
    Continue,
    Apply(Box<EffectLayerSpec>),
}

#[allow(clippy::too_many_arguments)]
fn inline_effect_specs(
    ctx: &LinePaintContext<'_>,
    items: &[LineItem],
    line: &LineBox,
    start_node: NodeId,
    own_node: Option<NodeId>,
    own_rect: Option<PhysicalRect>,
    run_rect: Option<PhysicalRect>,
) -> Vec<EffectLayerSpec> {
    let mut specs = Vec::new();
    let Some(doc) = ctx.doc else {
        return specs;
    };
    let Some(start) = resolve_element_node(doc, start_node) else {
        return specs;
    };
    let mut current = Some(start);
    while let Some(id) = current {
        if Some(id) == ctx.frag_node {
            break;
        }
        let candidate_rect = match own_rect {
            Some(rect) if own_node == Some(id) => rect,
            _ => {
                if let Some(found) = inline_decoration_rect(items, id, ctx.abs_origin) {
                    found
                } else if let Some(found) = line_bounds(ctx, line) {
                    found
                } else if let Some(found) = run_rect {
                    found
                } else {
                    break;
                }
            }
        };
        let step = doc.with_computed_style(id, |cv| {
            if !is_inline_level_style(cv) {
                return InlineEffectStep::Stop;
            }
            if !inline_element_has_effects(cv) {
                return InlineEffectStep::Continue;
            }
            InlineEffectStep::Apply(Box::new(crate::style_extract::extract_inline_effect_spec(
                cv,
                candidate_rect,
            )))
        });
        match step {
            Some(InlineEffectStep::Apply(spec)) => {
                specs.push(*spec);
                current = doc.links(id).and_then(|links| links.parent);
            }
            Some(InlineEffectStep::Stop) | None => break,
            Some(InlineEffectStep::Continue) => {
                current = doc.links(id).and_then(|links| links.parent);
            }
        }
    }
    specs.reverse();
    specs
}

fn paint_with_inline_effects<S: PaintSink>(
    sink: &mut S,
    effects: &[EffectLayerSpec],
    layer_budget: &mut usize,
    paint: impl FnOnce(&mut S),
) {
    let mut guards = Vec::with_capacity(effects.len());
    for spec in effects {
        guards.push(push_effects(sink, spec, layer_budget));
    }
    paint(sink);
    while let Some(guard) = guards.pop() {
        pop_effects(sink, guard, layer_budget);
    }
}

fn paint_inline_decoration<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    node_id: Option<NodeId>,
    local: PhysicalRect,
    margin_offset_x: f32,
    alpha: f32,
) {
    let target = decoration_target(ctx, local, margin_offset_x);
    let pushed = alpha < 1.0;
    if pushed {
        sink.push_opacity(alpha);
    }
    let mut painted = false;
    if let (Some(doc), Some(node_id)) = (ctx.doc, node_id) {
        if let Some(element) = resolve_element_node(doc, node_id) {
            let visible = doc
                .with_computed_style(element, |cv| {
                    if !matches!(
                        cv.get_inherited_box().visibility,
                        style::values::computed::Visibility::Visible
                    ) {
                        return false;
                    }
                    let radii = border_radii(cv, target);
                    let border = computed_border_widths(cv);
                    let padding = wave_layout::geometry::PhysicalEdges::default();
                    let layers = extract_background_layers_with_viewport(
                        cv,
                        Some(element),
                        target,
                        target,
                        target,
                        radii,
                        border,
                        padding,
                        ctx.provider,
                        Some(ctx.viewport_clip),
                    );
                    if !layers.is_empty() {
                        paint_backgrounds(
                            sink,
                            Some(element),
                            target,
                            radii,
                            ctx.viewport_clip,
                            &layers,
                        );
                        painted = true;
                    }
                    if border.top > 0.0
                        || border.right > 0.0
                        || border.bottom > 0.0
                        || border.left > 0.0
                    {
                        let spec = extract_border_spec(cv, border, target);
                        sink.begin_part(element, PaintPartKind::Border);
                        crate::borders_shadows::paint_borders(sink, target, &spec);
                        sink.end_part();
                        painted = true;
                    }
                    true
                })
                .unwrap_or(true);
            if !visible {
                if pushed {
                    sink.pop_opacity();
                }
                return;
            }
        }
    }
    if !painted && ctx.doc.is_none() && !(ctx.fragment_hidden && node_id.is_none()) {
        let color = ctx.decoration.map_or(ctx.text_color, |spec| spec.color);
        sink.fill_rect(target, color);
    }
    if pushed {
        sink.pop_opacity();
    }
}

fn is_html_table_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|el| {
        el.ns == wave_dom::NamespaceId::Html
            && matches!(
                &*el.local_name,
                "table"
                    | "thead"
                    | "tbody"
                    | "tfoot"
                    | "tr"
                    | "td"
                    | "th"
                    | "col"
                    | "colgroup"
                    | "caption"
            )
    })
}

fn is_decoration_boundary(
    cv: &style::properties::ComputedValues,
    doc: &Document,
    node: NodeId,
) -> bool {
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    let b = cv.get_box();
    if b.float.is_floating() || b.position.is_absolutely_positioned() {
        return true;
    }
    let display = b.display;
    if display.is_none() || display.is_contents() {
        return false;
    }
    if display.outside() == DisplayOutside::Inline && display.inside() != DisplayInside::Flow {
        return true;
    }
    let table_like = display.inside() == DisplayInside::Table
        || matches!(
            display.outside(),
            DisplayOutside::InternalTable | DisplayOutside::TableCaption
        );
    if table_like {
        return is_html_table_element(doc, node);
    }
    matches!(
        display.inside(),
        DisplayInside::Flex
            | DisplayInside::Grid
            | DisplayInside::GridLanes
            | DisplayInside::FlowRoot
    )
}

struct ResolvedTextRunStyle {
    color: Rgba8,
    opacity: f32,
    decorations: DecorationList,
    shadows: Vec<TextShadowSpec>,
    glyph_style: GlyphRunStyle,
}

fn fallback_decorations(decoration: Option<TextDecorationSpec>) -> DecorationList {
    let mut decorations = DecorationList::new();
    if let Some(spec) = decoration {
        decorations.push(DecorationRun {
            spec,
            style: DecorationStyle::Solid,
        });
    }
    decorations
}

fn resolve_text_run_style(
    ctx: &LinePaintContext<'_>,
    item: &LineItem,
) -> Option<ResolvedTextRunStyle> {
    let fallback = |decorations| ResolvedTextRunStyle {
        color: ctx.text_color,
        opacity: ctx.opacity,
        decorations,
        shadows: Vec::new(),
        glyph_style: GlyphRunStyle::default(),
    };
    let LineItem::TextRun {
        node_id,
        font_size_px,
        ..
    } = item
    else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let Some(doc) = ctx.doc else {
        if ctx.fragment_hidden {
            return None;
        }
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let Some(node) = node_id else {
        if ctx.fragment_hidden {
            return None;
        }
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let Some(element) = resolve_element_node(doc, *node) else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let Some((visible, color, shadows, (weight, font_style, stretch))) =
        doc.with_computed_style(element, |cv| {
            (
                matches!(
                    cv.get_inherited_box().visibility,
                    style::values::computed::Visibility::Visible
                ),
                absolute_to_rgba8(&cv.get_inherited_text().color),
                extract_text_shadows(cv),
                text_run_font(cv),
            )
        })
    else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let italic = font_style != FontStyle::Normal;
    let synthetic_oblique = italic
        && ctx.provider.is_some_and(|provider| {
            provider.synthetic_oblique(element, weight, font_style, stretch)
        });
    let glyph_style = GlyphRunStyle {
        weight,
        italic,
        synthetic_oblique,
    };
    if !visible {
        return None;
    }
    let mut inline_opacity = 1.0_f32;
    let mut decorations = DecorationList::new();
    let mut cur = Some(element);
    let mut below_frag = true;
    let root = doc.root();
    while let Some(id) = cur {
        if id == root {
            break;
        }
        if Some(id) == ctx.frag_node {
            below_frag = false;
        }
        let step = doc.with_computed_style(id, |cv| {
            let opacity = if below_frag {
                cv.get_effects().opacity.clamp(0.0, 1.0)
            } else {
                1.0
            };
            let boundary = is_decoration_boundary(cv, doc, id);
            let deco = extract_text_decoration(cv, *font_size_px).map(|spec| DecorationRun {
                spec,
                style: decoration_style(cv.get_text().text_decoration_style),
            });
            (opacity, boundary, deco)
        });
        let mut boundary = false;
        if let Some((opacity, is_boundary, deco)) = step {
            inline_opacity *= opacity;
            if let Some(run) = deco {
                decorations.push(run);
            }
            boundary = is_boundary;
        }
        if boundary {
            break;
        }
        cur = doc.links(id).and_then(|links| links.parent);
    }
    if decorations.is_empty() {
        decorations = fallback_decorations(ctx.decoration);
    }
    Some(ResolvedTextRunStyle {
        color,
        opacity: (inline_opacity * ctx.opacity).clamp(0.0, 1.0),
        decorations,
        shadows,
        glyph_style,
    })
}

struct TextClipBackground {
    bounds: PhysicalRect,
    radii: [CornerRadius; 4],
    layers: Vec<BackgroundLayer>,
}

fn text_run_rtl_override(ctx: &LinePaintContext<'_>, node_id: Option<NodeId>) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    let Some(element) = node_id.and_then(|id| resolve_element_node(doc, id)) else {
        return false;
    };
    doc.with_computed_style(element, |cv| {
        use style::values::computed::{DirectionProperty, UnicodeBidi};
        let overridden = matches!(
            *cv.get_unicode_bidi(),
            UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride
        );
        overridden
            && matches!(
                *cv.get_inherited_box().get_direction(),
                DirectionProperty::Rtl
            )
    })
    .unwrap_or(false)
}

fn text_clip_background(
    ctx: &LinePaintContext<'_>,
    tree: &FragmentTree,
    frag: &Fragment,
    items: &[LineItem],
    line: &LineBox,
    item: &LineItem,
) -> Option<TextClipBackground> {
    let LineItem::TextRun {
        node_id: Some(node),
        ..
    } = item
    else {
        return None;
    };
    let doc = ctx.doc?;
    let element = resolve_element_node(doc, *node)?;
    let (border_rect, padding_rect, content_rect, border, padding) =
        if ctx.frag_node == Some(element) && frag.node_id == Some(element) {
            let border_rect = PhysicalRect {
                x: ctx.abs_origin.x,
                y: ctx.abs_origin.y,
                width: frag.border_rect.width,
                height: frag.border_rect.height,
            };
            let border = frag.border(tree);
            let padding = frag.padding(tree);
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
            (border_rect, padding_rect, content_rect, border, padding)
        } else {
            let target = inline_decoration_rect(items, element, ctx.abs_origin)
                .or_else(|| line_bounds(ctx, line))
                .unwrap_or_else(|| text_run_rect(ctx, line, item));
            let border = doc
                .with_computed_style(element, computed_border_widths)
                .unwrap_or_default();
            (target, target, target, border, PhysicalEdges::default())
        };
    let radii = doc
        .with_computed_style(element, |cv| border_radii(cv, border_rect))
        .unwrap_or([CornerRadius::ZERO; 4]);
    let layers = doc.with_computed_style(element, |cv| {
        extract_background_clip_text_layers(
            cv,
            Some(element),
            border_rect,
            padding_rect,
            content_rect,
            radii,
            border,
            padding,
            ctx.provider,
            Some(ctx.viewport_clip),
        )
    })?;
    if layers.is_empty() {
        return None;
    }
    Some(TextClipBackground {
        bounds: border_rect,
        radii,
        layers,
    })
}

#[allow(clippy::too_many_arguments)]
fn paint_text_run<S: PaintSink>(
    sink: &mut S,
    tree: &FragmentTree,
    frag: &Fragment,
    items: &[LineItem],
    line: &LineBox,
    item: &LineItem,
    ctx: &LinePaintContext<'_>,
    style: ResolvedTextRunStyle,
    glyph_scratch: &mut Vec<PaintGlyph>,
) {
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
    let (bx, by) = (
        ctx.abs_origin.x + *x,
        ctx.abs_origin.y + line.rect.y + line.baseline,
    );
    let vert = *is_vertical;
    let se = *source_end;
    let rtl_override = text_run_rtl_override(ctx, *node_id);
    let rtl = *is_rtl || rtl_override;
    let ascending = source
        .windows(2)
        .all(|pair| pair[0].cluster <= pair[1].cluster);
    let reverse_source = rtl && ascending && source.len() > 1;
    glyph_scratch.clear();
    glyph_scratch.reserve(source.len());
    let mut pen = 0.0;
    let mut prev = None;
    let count = source.len();
    for index in 0..count {
        let glyph = if reverse_source {
            &source[count - 1 - index]
        } else {
            &source[index]
        };
        let cluster = glyph.cluster;
        let next = source.get(index + 1).map(|g| g.cluster);
        let next = if rtl { prev } else { next };
        let end = next
            .map_or(se, |c| if c > cluster { c } else { se })
            .max(cluster);
        let (ox, oy) = if vert { (pen, 0.0) } else { (bx + pen, by) };
        glyph_scratch.push(PaintGlyph {
            glyph_id: glyph.glyph_id,
            x: ox + glyph.x_offset,
            y: oy + glyph.y_offset,
            source_start: cluster,
            source_end: end,
        });
        pen += glyph.advance;
        prev = Some(cluster);
    }
    sink.set_glyph_run_style(Some(style.glyph_style));
    let text_hint = ctx
        .doc
        .and_then(|doc| (*node_id).and_then(|id| doc.text(id)));
    if let Some(bg) = text_clip_background(ctx, tree, frag, items, line, item) {
        sink.push_layer(BlendModeKind::Normal, 1.0, Some(ClipShape::Rect(bg.bounds)));
        paint_backgrounds(
            sink,
            None,
            bg.bounds,
            bg.radii,
            ctx.viewport_clip,
            &bg.layers,
        );
        sink.push_mask_layer(ClipShape::Rect(bg.bounds));
        if vert {
            sink.push_transform([0.0, 1.0, -1.0, 0.0, f64::from(bx), f64::from(by)]);
        }
        sink.draw_glyph_run(PaintGlyphRun {
            font_id: *font_id,
            font_size_px: *font_size_px,
            color: Rgba8::new(255, 255, 255, 255),
            baseline_y: by,
            is_vertical: vert,
            glyphs: glyph_scratch.as_slice(),
        });
        if vert {
            sink.pop_transform();
        }
        sink.pop_mask_layer();
        sink.pop_layer();
    }
    if vert {
        sink.push_transform([0.0, 1.0, -1.0, 0.0, f64::from(bx), f64::from(by)]);
    }
    let mut shadow_glyphs: Vec<PaintGlyph> = Vec::with_capacity(glyph_scratch.len());
    for shadow in style.shadows.iter().rev() {
        let color = shadow.color.with_opacity(style.opacity);
        if color.is_transparent() {
            continue;
        }
        let (dx, dy, baseline) = if vert {
            (shadow.dy, -shadow.dx, by)
        } else {
            (shadow.dx, shadow.dy, by + shadow.dy)
        };
        shadow_glyphs.clear();
        shadow_glyphs.extend(glyph_scratch.iter().map(|glyph| PaintGlyph {
            x: glyph.x + dx,
            y: glyph.y + dy,
            ..*glyph
        }));
        let blurred = shadow.blur > 0.0;
        if blurred {
            sink.push_layer_filter(&[FilterOp::GaussianBlur(shadow.blur * 0.5)]);
            sink.push_layer(BlendModeKind::Normal, 1.0, None);
        }
        sink.draw_glyph_run(PaintGlyphRun {
            font_id: *font_id,
            font_size_px: *font_size_px,
            color,
            baseline_y: baseline,
            is_vertical: vert,
            glyphs: &shadow_glyphs,
        });
        if blurred {
            sink.pop_layer();
        }
    }
    if let Some(node) = node_id {
        sink.begin_part(*node, PaintPartKind::Text);
    }
    if let Some(text) = text_hint {
        sink.begin_text_run_hint(text);
    }
    sink.draw_glyph_run(PaintGlyphRun {
        font_id: *font_id,
        font_size_px: *font_size_px,
        color: style.color.with_opacity(style.opacity),
        baseline_y: by,
        is_vertical: vert,
        glyphs: glyph_scratch.as_slice(),
    });
    if text_hint.is_some() {
        sink.end_text_run_hint();
    }
    if node_id.is_some() {
        sink.end_part();
    }
    sink.set_glyph_run_style(None);
    if vert {
        sink.pop_transform();
    }
    if !style.decorations.is_empty() {
        let size = positive_or(*font_size_px, 0.0);
        let lines = [
            (TextDecorationFlags::UNDERLINE, 0.1),
            (TextDecorationFlags::OVERLINE, -0.8),
            (TextDecorationFlags::LINE_THROUGH, -0.3),
        ];
        let w = width.max(0.0);
        let began = style.decorations.any_flags();
        if let Some(node) = node_id {
            if began {
                sink.begin_part(*node, PaintPartKind::TextDecoration);
            }
        }
        for run in style.decorations.iter().rev() {
            let spec = run.spec;
            let thickness = positive_or(spec.thickness, DEFAULT_THICKNESS);
            let color = spec.color.with_opacity(style.opacity);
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
                paint_decoration_line(sink, line_rect, thickness, run.style, color, vert);
            }
        }
        if began && node_id.is_some() {
            sink.end_part();
        }
    }
}

fn paint_decoration_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    thickness: f32,
    style: DecorationStyle,
    color: Rgba8,
    vertical: bool,
) {
    match style {
        DecorationStyle::Solid => sink.fill_rect(line_rect, color),
        DecorationStyle::Double => paint_double_line(sink, line_rect, thickness, color, vertical),
        DecorationStyle::Dotted => {
            paint_dashed_line(
                sink, line_rect, thickness, thickness, thickness, color, vertical,
            );
        }
        DecorationStyle::Dashed => {
            let dash = (thickness * 3.0).max(thickness);
            paint_dashed_line(sink, line_rect, thickness, dash, thickness, color, vertical);
        }
        DecorationStyle::Wavy => paint_wavy_line(sink, line_rect, thickness, color, vertical),
    }
}

fn paint_double_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    thickness: f32,
    color: Rgba8,
    vertical: bool,
) {
    let part = (thickness / 3.0).max(0.25);
    let gap = (thickness - part * 2.0).max(0.0);
    let second_offset = part + gap;
    let first = if vertical {
        rect(line_rect.x, line_rect.y, part, line_rect.height)
    } else {
        rect(line_rect.x, line_rect.y, line_rect.width, part)
    };
    let second = if vertical {
        rect(
            line_rect.x + second_offset,
            line_rect.y,
            part,
            line_rect.height,
        )
    } else {
        rect(
            line_rect.x,
            line_rect.y + second_offset,
            line_rect.width,
            part,
        )
    };
    sink.fill_rect(first, color);
    sink.fill_rect(second, color);
}

fn paint_dashed_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    _thickness: f32,
    dash: f32,
    gap: f32,
    color: Rgba8,
    vertical: bool,
) {
    let length = if vertical {
        line_rect.height
    } else {
        line_rect.width
    };
    if length <= 0.0 || dash <= 0.0 {
        return;
    }
    let period = (dash + gap).max(dash);
    let mut offset = 0.0;
    let mut drawn = 0usize;
    while offset < length && drawn < MAX_DECORATION_SEGMENTS {
        let segment = dash.min(length - offset);
        let segment_rect = if vertical {
            rect(line_rect.x, line_rect.y + offset, line_rect.width, segment)
        } else {
            rect(line_rect.x + offset, line_rect.y, segment, line_rect.height)
        };
        sink.fill_rect(segment_rect, color);
        offset += period;
        drawn += 1;
    }
}

fn paint_wavy_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    thickness: f32,
    color: Rgba8,
    vertical: bool,
) {
    let length = if vertical {
        line_rect.height
    } else {
        line_rect.width
    };
    if length <= 0.0 {
        return;
    }
    let step = (thickness * 2.0).max(1.0);
    let amplitude = (thickness * 0.5).max(0.0);
    let mut offset = 0.0;
    let mut index = 0usize;
    while offset < length && index < MAX_DECORATION_SEGMENTS {
        let segment = step.min(length - offset);
        let shift = if index.is_multiple_of(2) {
            -amplitude
        } else {
            amplitude
        };
        let segment_rect = if vertical {
            rect(
                line_rect.x + shift,
                line_rect.y + offset,
                line_rect.width,
                segment,
            )
        } else {
            rect(
                line_rect.x + offset,
                line_rect.y + shift,
                segment,
                line_rect.height,
            )
        };
        sink.fill_rect(segment_rect, color);
        offset += step;
        index += 1;
    }
}

/// Paint a semantic form control inside `control`.
pub fn paint_form_control<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    control: PhysicalRect,
    spec: &FormControlPaintSpec,
) {
    let part = match spec {
        FormControlPaintSpec::Checkbox { checked, .. } => {
            PaintPartKind::Checkbox { checked: *checked }
        }
        FormControlPaintSpec::Radio { checked, .. } => PaintPartKind::Radio { checked: *checked },
        _ => PaintPartKind::FormControl,
    };
    if let Some(node) = node {
        sink.begin_part(node, part);
    }
    match spec {
        FormControlPaintSpec::TextField {
            text,
            placeholder,
            is_placeholder,
            accent,
            text_color,
            placeholder_color,
            caret,
        } => {
            paint_control_box(sink, control, *accent);
            let (content, color) = if *is_placeholder {
                (placeholder.as_str(), *placeholder_color)
            } else {
                (text.as_str(), *text_color)
            };
            let text_rect = inset_rect(control);
            if !content.is_empty() {
                sink.draw_form_control_text(text_rect, content, color);
            }
            if let Some(caret) = caret {
                paint_form_caret(sink, text_rect, content, *caret);
            }
        }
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
        FormControlPaintSpec::Select { label, accent } => {
            paint_control_box(sink, control, *accent);
            let height = control.height.max(0.0);
            let chevron_h = height * 0.25;
            let pad = height * 0.25;
            let max_width = (control.width - pad * 2.0).max(0.0);
            let chevron_w = (height * 0.5).min(max_width);
            let x = control.x + control.width - pad - chevron_w;
            let y = control.y + (control.height - chevron_h) * 0.5;
            sink.fill_rect(rect(x, y, chevron_w, chevron_h), *accent);
            if !label.is_empty() {
                sink.draw_form_control_text(inset_rect(control), label, Rgba8::BLACK);
            }
        }
    }
    if node.is_some() {
        sink.end_part();
    }
}

/// UA default placeholder colour used when no ::placeholder rule matches.
pub const PLACEHOLDER_COLOR: Rgba8 = Rgba8::new(117, 117, 117, 255);

fn paint_form_caret<S: PaintSink>(
    sink: &mut S,
    text_rect: PhysicalRect,
    content: &str,
    caret: CaretPaint,
) {
    let font_size = if text_rect.height.is_finite() {
        text_rect.height.clamp(1.0, 256.0)
    } else {
        16.0
    };
    let count = content.chars().take(caret.offset).count() as f32;
    let x = text_rect.x + count * font_size * 0.6;
    let max_x = text_rect.x + text_rect.width - 1.0;
    let x = x.clamp(text_rect.x, max_x.max(text_rect.x));
    sink.fill_rect(
        rect(x, text_rect.y, 1.0, text_rect.height.max(0.0)),
        caret.color,
    );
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
    use super::{linear_gradient_endpoints, paint_backgrounds, paint_form_control, paint_line_boxes, paint_line_boxes_with_context, rect};
    use super::{BackgroundLayer, FormControlPaintSpec, LinePaintContext, TextDecorationFlags, TextDecorationSpec, MAX_GRADIENT_TILE_STOPS, MAX_TILES_PER_AXIS, MAX_TOTAL_TILES};
    use crate::borders_shadows::CornerRadius;
    use crate::ksc0_sink::{Ksc0Sink, HEADER_SIZE};
    use crate::{BlendModeKind, ClipShape, FilterOp, GradientSpace, GradientStop, PaintGlyph, PaintGlyphRun, PaintPartKind, PaintSink, Rgba8};
    use wave_dom::{Document, NodeId};
    use wave_layout::fragment::{Fragment, FragmentPayload, FragmentTree, LineBox, LineItem};
    use wave_layout::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize}; use wave_layout::BoxId;
    use wave_text::shape::ShapedGlyph;

    type GlyphRun = (Rgba8, f32, bool, Vec<PaintGlyph>);

    #[derive(Default)]
    struct RecordingSink {
        fills: Vec<(PhysicalRect, Rgba8)>, images: Vec<(PhysicalRect, u64)>,
        transforms: Vec<[f64; 6]>, opacities: Vec<f32>,
        parts: Vec<PaintPartKind>, glyph_runs: Vec<GlyphRun>,
        gradients: Vec<(&'static str, PhysicalRect)>,
        gradient_stops: Vec<Vec<GradientStop>>,
        form_texts: Vec<(PhysicalRect, String, Rgba8)>,
        layer_filters: Vec<Vec<FilterOp>>,
        layers: Vec<(BlendModeKind, f32)>,
        events: Vec<&'static str>,
    }

    impl PaintSink for RecordingSink {
        fn push_transform(&mut self, m: [f64; 6]) { self.transforms.push(m); }
        fn pop_transform(&mut self) {}
        fn push_clip(&mut self, _: ClipShape) {} fn pop_clip(&mut self) {}
        fn push_opacity(&mut self, a: f32) { self.opacities.push(a); } fn pop_opacity(&mut self) {}
        fn push_layer_filter(&mut self, filters: &[FilterOp]) { self.layer_filters.push(filters.to_vec()); self.events.push("layer_filter"); }
        fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, _: Option<ClipShape>) { self.layers.push((blend, alpha)); self.events.push("layer"); }
        fn pop_layer(&mut self) { self.events.push("/layer"); }
        fn fill_rect(&mut self, r: PhysicalRect, c: Rgba8) { self.fills.push((r, c)); self.events.push("fill"); }
        fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) { self.glyph_runs.push((run.color, run.baseline_y, run.is_vertical, run.glyphs.to_vec())); self.events.push("glyph"); }
        fn draw_image_ref(&mut self, r: PhysicalRect, h: u64) { self.images.push((r, h)); }
        fn draw_linear_gradient(&mut self, r: PhysicalRect, _: [f32;2], _: [f32;2], s: &[GradientStop]) { self.record_gradient("linear", r, s); }
        fn draw_linear_gradient_repeating(&mut self, r: PhysicalRect, _: [f32;2], _: [f32;2], s: &[GradientStop]) { self.record_gradient("linear-repeating", r, s); }
        fn draw_radial_gradient(&mut self, r: PhysicalRect, _: [f32;2], _: [f32;2], s: &[GradientStop]) { self.record_gradient("radial", r, s); }
        fn draw_radial_gradient_repeating(&mut self, r: PhysicalRect, _: [f32;2], _: [f32;2], s: &[GradientStop]) { self.record_gradient("radial-repeating", r, s); }
        fn draw_conic_gradient(&mut self, r: PhysicalRect, _: [f32;2], _: f32, s: &[GradientStop]) { self.record_gradient("conic", r, s); }
        fn draw_conic_gradient_repeating(&mut self, r: PhysicalRect, _: [f32;2], _: f32, s: &[GradientStop]) { self.record_gradient("conic-repeating", r, s); }
        fn draw_form_control_text(&mut self, r: PhysicalRect, text: &str, color: Rgba8) { self.form_texts.push((r, text.to_owned(), color)); }
        fn begin_part(&mut self, _: NodeId, p: PaintPartKind) { self.parts.push(p); self.events.push("part"); } fn end_part(&mut self) { self.events.push("end"); }
    }

    impl RecordingSink {
        fn record_gradient(&mut self, kind: &'static str, r: PhysicalRect, s: &[GradientStop]) {
            self.gradients.push((kind, r));
            self.gradient_stops.push(s.to_vec());
        }
    }

    fn node(i: u32) -> NodeId { NodeId::from_index(i).expect("node id") }
    fn assert_close(a: f32, e: f32) { assert!((a - e).abs() < 1e-3, "expected {e}, got {a}"); }
    fn assert_rect_close(a: PhysicalRect, e: PhysicalRect) {
        assert_close(a.x, e.x); assert_close(a.y, e.y); assert_close(a.width, e.width); assert_close(a.height, e.height);
    }
    fn fragment(payload: FragmentPayload) -> Fragment {
        let mut fragment = Fragment::new(
            BoxId::from_index(0).expect("box id"),
            None,
            PhysicalRect::default(),
        );
        fragment.set_payload(payload);
        fragment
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
    fn ksc0_u16(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes(bytes[offset..offset + 2].try_into().expect("u16 bytes"))
    }
    fn ksc0_f32(bytes: &[u8], offset: usize) -> f32 {
        f32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("f32 bytes"))
    }
    fn paint_ksc0(layer: BackgroundLayer, border: PhysicalRect) -> Vec<u8> {
        let mut sink = Ksc0Sink::new(border.width as u32, border.height as u32, false);
        paint_backgrounds(&mut sink, None, border, [CornerRadius::ZERO; 4], border, &[layer]);
        sink.finish().to_vec()
    }

    #[test]
    fn tiled_background_skips_offscreen_tiles_and_caps_count() {
        let tiled = |image_hash, size| BackgroundLayer::TiledImage {
            image_hash, tile_size: PhysicalSize { width: size, height: size },
            tile_position: PhysicalPoint { x: 0.0, y: 0.0 },
            repeat_x: true, repeat_y: true, clip: None, work: None,
        };
        let mut sink = RecordingSink::default();
        let border = rect(0.0, 0.0, 1000.0, 1000.0);
        paint_backgrounds(&mut sink, Some(node(0)), border, [CornerRadius::ZERO; 4], rect(500.0, 500.0, 20.0, 20.0), &[tiled(7, 10.0)]);
        assert_eq!(sink.parts, [PaintPartKind::Background]);
        assert_eq!(sink.images.len(), 4);
        for (tile, hash) in &sink.images {
            assert_eq!(*hash, 7);
            assert!(tile.x >= 500.0 && tile.x < 520.0);
            assert!(tile.y >= 500.0 && tile.y < 520.0);
        }
        let mut capped = RecordingSink::default();
        let wide = rect(0.0, 0.0, 2048.0, 2.0);
        paint_backgrounds(&mut capped, Some(node(0)), wide, [CornerRadius::ZERO; 4], wide, &[tiled(9, 1.0)]);
        assert_eq!(capped.images.len(), MAX_TILES_PER_AXIS * 2);
        let mut total_capped = RecordingSink::default();
        let square = rect(0.0, 0.0, 2048.0, 2048.0);
        paint_backgrounds(&mut total_capped, Some(node(0)), square, [CornerRadius::ZERO; 4], square, &[tiled(11, 1.0)]);
        assert_eq!(total_capped.images.len(), MAX_TOTAL_TILES);
    }

    #[test]
    fn gradient_layers_emit_their_kinds() {
        let mut sink = RecordingSink::default();
        let border = rect(0.0, 0.0, 100.0, 50.0);
        let layers = [
            BackgroundLayer::LinearGradient { rect: border, angle_deg: 90.0, stops: Vec::new(), space: GradientSpace::Srgb, repeating: false, repeat: [true, true], clip: None },
            BackgroundLayer::RadialGradient { rect: border, center: [50.0, 25.0], radii: [25.0, 25.0], stops: Vec::new(), space: GradientSpace::Srgb, repeating: false, repeat: [true, true], clip: None },
            BackgroundLayer::ConicGradient { rect: border, center: [50.0, 25.0], angle_deg: 0.0, stops: Vec::new(), space: GradientSpace::Srgb, repeating: false, repeat: [true, true], clip: None },
        ];
        paint_backgrounds(&mut sink, Some(node(0)), border, [CornerRadius::ZERO; 4], border, &layers);
        assert_eq!(sink.gradients.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), ["linear", "radial", "conic"]);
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
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&[first, second], false);
        let vertical = ShapedGlyph { y_advance: 10.0, ..glyph(9, 0) };
        let (vertical_start, vertical_len) = tree.push_shaped_glyphs(&[vertical], true);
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
        let mut glyph_scratch = Vec::new();
        paint_line_boxes(&mut sink, &tree, &frag, PhysicalPoint { x: 100.0, y: 200.0 }, Rgba8::new(10, 20, 30, 255), 0.5, Some(spec), &mut glyph_scratch);
        assert_eq!(sink.parts, [PaintPartKind::Text, PaintPartKind::TextDecoration, PaintPartKind::Text, PaintPartKind::TextDecoration]);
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
        assert!(sink.events.iter().position(|e| *e == "fill").unwrap() < sink.events.iter().position(|e| *e == "glyph").unwrap());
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
        assert_eq!(checkbox.parts, [PaintPartKind::Checkbox { checked: true }]);
        assert_rect_close(checkbox.fills[1].0, rect(14.0, 14.0, 8.0, 8.0)); assert_eq!(checkbox.fills[1].1, accent);
        let unchecked = paint_control(3, rect(10.0, 10.0, 16.0, 16.0), &FormControlPaintSpec::Checkbox { checked: false, accent });
        assert_eq!(unchecked.parts, [PaintPartKind::Checkbox { checked: false }]);
        let radio = paint_control(4, rect(0.0, 0.0, 16.0, 16.0), &FormControlPaintSpec::Radio { checked: true, accent });
        assert_eq!(radio.parts, [PaintPartKind::Radio { checked: true }]);
        let select_spec = FormControlPaintSpec::Select { label: "Choice".to_owned(), accent };
        let select = paint_control(2, rect(0.0, 0.0, 120.0, 21.0), &select_spec);
        assert_eq!(select.parts, [PaintPartKind::FormControl]);
        assert_rect_close(select.fills[1].0, rect(104.25, 7.875, 10.5, 5.25)); assert_eq!(select.fills[1].1, accent);
        assert_eq!(select.form_texts.len(), 1); assert_eq!(select.form_texts[0].1, "Choice");
        let text_spec = FormControlPaintSpec::TextField { text: "hello".to_owned(), placeholder: "hint".to_owned(), is_placeholder: false, accent, text_color: Rgba8::BLACK, placeholder_color: super::PLACEHOLDER_COLOR, caret: None };
        let field = paint_control(5, rect(0.0, 0.0, 100.0, 20.0), &text_spec);
        assert_eq!(field.form_texts.len(), 1); assert_eq!(field.form_texts[0].1, "hello");
        let placeholder_spec = FormControlPaintSpec::TextField { text: String::new(), placeholder: "hint".to_owned(), is_placeholder: true, accent, text_color: Rgba8::BLACK, placeholder_color: super::PLACEHOLDER_COLOR, caret: None };
        let placeholder = paint_control(6, rect(0.0, 0.0, 100.0, 20.0), &placeholder_spec);
        assert_eq!(placeholder.form_texts.len(), 1); assert_eq!(placeholder.form_texts[0].1, "hint");
    }

    fn styled_doc(html: &str, selector: &str) -> (Document, NodeId) {
        let mut doc = Document::from_html(html);
        doc.resolve_styles();
        let node = doc.query_selector(doc.root(), selector).unwrap().unwrap();
        (doc, node)
    }

    #[test]
    fn inline_decoration_with_doc_paints_nothing_without_background_or_border() {
        let (doc, span) = styled_doc("<!doctype html><html><body><span id='s'>x</span></body></html>", "#s");
        let mut tree = FragmentTree::new();
        let lines = [line(&mut tree, 12.0, &[LineItem::InlineBoxDecoration {
            node_id: Some(span), rect: rect(0.0, 0.0, 10.0, 10.0), margin_offset_x: 0.0, opacity: 1.0,
        }])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: None, abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::new(255, 0, 0, 255), opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 100.0, 100.0), provider: None, fragment_hidden: false,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, &tree, &frag, &ctx, &mut budget, &mut Vec::new());
        assert!(sink.fills.is_empty());
    }

    #[test]
    fn text_shadow_paints_offset_glyph_run_before_main_run() {
        let (doc, div) = styled_doc(
            "<!doctype html><html><head><style>#t{color:rgb(0,0,0);text-shadow:2px 3px rgb(255,0,0)}</style></head><body><div id='t'>Hi</div></body></html>",
            "#t",
        );
        let mut tree = FragmentTree::new();
        let shaped = [ShapedGlyph { x_advance: 8.0, ..glyph(5, 0) }];
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
        let mut run = text_run(0, glyph_start, glyph_len, 1, false);
        if let LineItem::TextRun { node_id, .. } = &mut run { *node_id = Some(div); }
        let lines = [line(&mut tree, 12.0, &[run])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(div), abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, &tree, &frag, &ctx, &mut budget, &mut Vec::new());
        assert_eq!(sink.glyph_runs.len(), 2);
        assert_eq!(sink.glyph_runs[0].0, Rgba8::new(255, 0, 0, 255));
        assert_close(sink.glyph_runs[0].1, 35.0);
        assert_close(sink.glyph_runs[0].3[0].x, 17.0);
        assert_eq!(sink.glyph_runs[1].0, Rgba8::BLACK);
        assert_eq!(sink.events, ["glyph", "part", "glyph", "end"]);
    }

    #[test]
    fn text_decoration_propagates_through_in_flow_blocks_but_stops_at_boundaries() {
        let (doc, inner) = styled_doc(
            "<!doctype html><html><head><style>#outer{text-decoration:underline;color:rgb(0,0,0)}</style></head><body><div id='outer'><div id='inner'>Hello</div></div></body></html>",
            "#inner",
        );
        let mut tree = FragmentTree::new();
        let shaped = [ShapedGlyph { x_advance: 8.0, ..glyph(5, 0) }];
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
        let mut run = text_run(0, glyph_start, glyph_len, 1, false);
        if let LineItem::TextRun { node_id, .. } = &mut run { *node_id = Some(inner); }
        let lines = [line(&mut tree, 12.0, &[run])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(inner), abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, &tree, &frag, &ctx, &mut budget, &mut Vec::new());
        assert!(sink.parts.contains(&PaintPartKind::TextDecoration));
        assert!(!sink.fills.is_empty());
        let (doc_boundary, abs_inner) = styled_doc(
            "<!doctype html><html><head><style>#outer{text-decoration:underline;color:rgb(0,0,0)}#inner{position:absolute}</style></head><body><div id='outer'><div id='inner'>Hello</div></div></body></html>",
            "#inner",
        );
        let mut tree = FragmentTree::new();
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
        let mut run = text_run(0, glyph_start, glyph_len, 1, false);
        if let LineItem::TextRun { node_id, .. } = &mut run { *node_id = Some(abs_inner); }
        let lines = [line(&mut tree, 12.0, &[run])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let ctx = LinePaintContext {
            doc: Some(&doc_boundary), frag_node: Some(abs_inner), abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, &tree, &frag, &ctx, &mut budget, &mut Vec::new());
        assert!(sink.fills.is_empty());
        assert!(!sink.parts.contains(&PaintPartKind::TextDecoration));
    }

    #[test]
    fn gradient_repeat_tiles_and_repeating_layers_keep_original_stops() {
        let border = rect(0.0, 0.0, 100.0, 100.0);
        let tile = rect(0.0, 0.0, 20.0, 20.0);
        let layer = BackgroundLayer::LinearGradient {
            rect: tile, angle_deg: 90.0,
            stops: vec![GradientStop { offset: 0.0, color: Rgba8::BLACK }, GradientStop { offset: 0.25, color: Rgba8::WHITE }],
            space: GradientSpace::Srgb, repeating: true, repeat: [true, true], clip: None,
        };
        let mut sink = RecordingSink::default();
        paint_backgrounds(&mut sink, Some(node(0)), border, [CornerRadius::ZERO; 4], border, &[layer]);
        assert_eq!(sink.gradients.len(), 25);
        assert!(sink.gradients.iter().all(|(kind, r)| *kind == "linear-repeating" && (r.width - 20.0).abs() < 1e-3 && (r.height - 20.0).abs() < 1e-3));
        let stops = &sink.gradient_stops[0];
        assert_eq!(stops.len(), 2);
        assert_close(stops[0].offset, 0.0);
        assert_close(stops[1].offset, 0.25);
        let no_repeat = BackgroundLayer::LinearGradient {
            rect: tile, angle_deg: 90.0, stops: Vec::new(), space: GradientSpace::Srgb, repeating: false, repeat: [false, false], clip: None,
        };
        let mut single = RecordingSink::default();
        paint_backgrounds(&mut single, Some(node(0)), border, [CornerRadius::ZERO; 4], border, &[no_repeat]);
        assert_eq!(single.gradients.len(), 1);
        assert_eq!(single.gradients[0].0, "linear");
    }

    #[test]
    fn repeating_gradients_normalize_ksc0_period_and_extend() {
        let border = rect(0.0, 0.0, 100.0, 100.0);
        let stops = vec![
            GradientStop { offset: 0.0, color: Rgba8::BLACK },
            GradientStop { offset: 0.25, color: Rgba8::WHITE },
        ];
        let make_layer = |kind: u8, repeating: bool| match kind {
            0 => BackgroundLayer::LinearGradient { rect: border, angle_deg: 90.0, stops: stops.clone(), space: GradientSpace::Srgb, repeating, repeat: [false, false], clip: None },
            1 => BackgroundLayer::RadialGradient { rect: border, center: [50.0, 50.0], radii: [25.0, 25.0], stops: stops.clone(), space: GradientSpace::Srgb, repeating, repeat: [false, false], clip: None },
            _ => BackgroundLayer::ConicGradient { rect: border, center: [50.0, 50.0], angle_deg: 0.0, stops: stops.clone(), space: GradientSpace::Srgb, repeating, repeat: [false, false], clip: None },
        };
        let cases = [(0u8, 26usize), (1, 34), (2, 26)];
        for (kind, stop_count_offset) in cases {
            for repeating in [false, true] {
                let bytes = paint_ksc0(make_layer(kind, repeating), border);
                let base = HEADER_SIZE + 5;
                assert_eq!(bytes[base + 4], 0x01, "PAINT_GRADIENT kind {kind}");
                assert_eq!(bytes[base + 5], kind);
                let expected_extend = u8::from(repeating || kind == 2);
                assert_eq!(bytes[base + 6], expected_extend, "extend kind {kind}");
                let count_at = base + stop_count_offset;
                let count = ksc0_u16(&bytes, count_at);
                assert_close(ksc0_f32(&bytes, count_at + 2), 0.0);
                if kind == 2 && !repeating {
                    assert_eq!(count, 3, "windowed conic stops");
                    assert_close(ksc0_f32(&bytes, count_at + 2 + 21), 0.25);
                    assert_close(ksc0_f32(&bytes, count_at + 2 + 42), 1.0);
                } else {
                    assert_eq!(count, 2, "normalized period stops");
                    assert_close(ksc0_f32(&bytes, count_at + 2 + 21), 1.0);
                }
            }
        }
    }

    #[test]
    fn inline_decoration_fixed_background_sizes_against_viewport() {
        let (doc, span) = styled_doc(
            "<!doctype html><html><head><style>#s{background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255));background-attachment:fixed;background-repeat:no-repeat}</style></head><body><span id='s'>x</span></body></html>",
            "#s",
        );
        let mut tree = FragmentTree::new();
        let lines = [line(&mut tree, 12.0, &[LineItem::InlineBoxDecoration {
            node_id: Some(span), rect: rect(0.0, 0.0, 20.0, 20.0), margin_offset_x: 0.0, opacity: 1.0,
        }])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: None, abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 100.0, 100.0), provider: None, fragment_hidden: false,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, &tree, &frag, &ctx, &mut budget, &mut Vec::new());
        let (_, gradient_rect) = sink.gradients.iter().find(|(kind, _)| *kind == "linear").expect("fixed gradient");
        assert_close(gradient_rect.width, 100.0);
        assert_close(gradient_rect.height, 100.0);
    }

    #[test]
    fn ancestor_and_span_text_decorations_keep_distinct_colors() {
        let (doc, inner) = styled_doc(
            "<!doctype html><html><head><style>#outer{color:rgb(255,0,0);text-decoration:underline}#inner{color:rgb(0,0,255);text-decoration:overline;text-decoration-style:double}</style></head><body><div id='outer'><span id='inner'>Hi</span></div></body></html>",
            "#inner",
        );
        let mut tree = FragmentTree::new();
        let shaped = [ShapedGlyph { x_advance: 8.0, ..glyph(5, 0) }];
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
        let mut run = text_run(0, glyph_start, glyph_len, 1, false);
        if let LineItem::TextRun { node_id, .. } = &mut run { *node_id = Some(inner); }
        let lines = [line(&mut tree, 12.0, &[run])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: None, abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, &tree, &frag, &ctx, &mut budget, &mut Vec::new());
        let red = Rgba8::new(255, 0, 0, 255);
        let blue = Rgba8::new(0, 0, 255, 255);
        let red_fills: Vec<_> = sink.fills.iter().filter(|(_, color)| *color == red).collect();
        let blue_fills: Vec<_> = sink.fills.iter().filter(|(_, color)| *color == blue).collect();
        assert_eq!(red_fills.len(), 1, "one red underline");
        assert_eq!(blue_fills.len(), 2, "double blue overline draws two strokes");
        assert!(red_fills[0].0.y > blue_fills[0].0.y, "underline sits below overline");
    }

    #[test]
    fn text_shadow_paints_reverse_order_with_blur_layer() {
        let (doc, div) = styled_doc(
            "<!doctype html><html><head><style>#t{color:rgb(0,0,0);text-shadow:2px 0 2px rgb(255,0,0),4px 0 rgb(0,255,0)}</style></head><body><div id='t'>Hi</div></body></html>",
            "#t",
        );
        let mut tree = FragmentTree::new();
        let shaped = [ShapedGlyph { x_advance: 8.0, ..glyph(5, 0) }];
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
        let mut run = text_run(0, glyph_start, glyph_len, 1, false);
        if let LineItem::TextRun { node_id, .. } = &mut run { *node_id = Some(div); }
        let lines = [line(&mut tree, 12.0, &[run])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(FragmentPayload::LineRange { start, len });
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(div), abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, &tree, &frag, &ctx, &mut budget, &mut Vec::new());
        assert_eq!(sink.glyph_runs.len(), 3);
        assert_eq!(sink.glyph_runs[0].0, Rgba8::new(0, 255, 0, 255), "last listed shadow paints first");
        assert_eq!(sink.glyph_runs[1].0, Rgba8::new(255, 0, 0, 255), "first listed shadow paints last");
        assert_eq!(sink.glyph_runs[2].0, Rgba8::BLACK);
        assert_eq!(sink.layer_filters, vec![vec![FilterOp::GaussianBlur(1.0)]]);
        assert_eq!(sink.layers, vec![(BlendModeKind::Normal, 1.0)]);
        assert_eq!(sink.events, ["glyph", "layer_filter", "layer", "glyph", "/layer", "part", "glyph", "end"]);
    }

    #[test]
    fn tiled_gradient_caps_tile_stop_product() {
        let stops: Vec<GradientStop> = (0..256)
            .map(|index| GradientStop { offset: index as f32 / 255.0, color: Rgba8::new(index as u8, 0, 0, 255) })
            .collect();
        let layer = BackgroundLayer::LinearGradient {
            rect: rect(0.0, 0.0, 1.0, 1.0), angle_deg: 90.0, stops,
            space: GradientSpace::Srgb, repeating: false, repeat: [true, true], clip: None,
        };
        let border = rect(0.0, 0.0, 100.0, 100.0);
        let mut sink = RecordingSink::default();
        paint_backgrounds(&mut sink, Some(node(0)), border, [CornerRadius::ZERO; 4], border, &[layer]);
        assert!(!sink.gradients.is_empty());
        assert!(sink.gradients.len() <= MAX_GRADIENT_TILE_STOPS / 256);
        assert!(sink.gradients.len() * 256 <= MAX_GRADIENT_TILE_STOPS);
    }
}
