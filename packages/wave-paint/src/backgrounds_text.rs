// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Viewport-clipped backgrounds, line-box text, and form control painting.

use crate::borders_shadows::{build_contour_path_elliptical, CornerRadius};
use crate::box_styles::{BoxStyles, PseudoBox};
use crate::effects_replaced::{extract_mask_spec, pop_effects, push_effects, EffectLayerSpec};
use crate::selected_text::{source_text, split_selected, SelectedTexts, SourceText};
use crate::style_extract::{
    absolute_to_rgba8, border_radii, computed_border_widths, extract_background_clip_text_layers,
    extract_background_layers_with_viewport, extract_border_spec_with_radii,
    extract_inline_effect_spec, extract_text_decoration, extract_text_shadows, has_background,
    has_background_clip_text, resolve_box_element, resolve_color, resolve_element_node,
    text_run_font,
};
use crate::{
    BlendModeKind, ClipShape, FilterOp, GlyphRunStyle, GradientSpace, GradientStop, PaintGlyph,
    PaintGlyphRun, PaintPartKind, PaintResourceProvider, PaintSink, Rgba8,
};
use rustc_hash::FxHashMap;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::ops::Range;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use wave_text::fonts::FontStyle;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{FragmentGlyph, LineBox, LineItem};
use wave_layout::geometry::{
    snap_to_pixel, Direction, LogicalEdges, PhysicalEdges, PhysicalPoint, PhysicalRect,
    PhysicalSize, WritingMode,
};
use wave_layout::sort::sort_keyed;
use wave_layout::view::{LayoutView, LineCache, Piece, Rounded, ViewItem};
use wave_layout::BoxId;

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

/// Semantic form control appearance and text payload.
#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum FormControlPaintSpec {
    Checkbox { checked: bool, accent: Rgba8 },
    Radio { checked: bool, accent: Rgba8 },
    Range { fraction: f32, accent: Rgba8 },
    Select {
        label: String,
        text_color: Rgba8,
        font_size: f32,
        draw_box: bool,
        appearance_none: bool,
    },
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
    truncated: bool,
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
    let (col_start, col_count, cols_clamped) =
        tile_axis_range(tile_position.x, tile.width, vx0, vx1, repeat[0])?;
    let (row_start, row_count, rows_clamped) =
        tile_axis_range(tile_position.y, tile.height, vy0, vy1, repeat[1])?;
    let tiles = (col_count as usize).saturating_mul(row_count as usize);
    let total = tiles.min(max_tiles);
    (total > 0).then_some(TileGrid {
        col_start,
        col_count,
        row_start,
        row_count,
        total,
        truncated: cols_clamped || rows_clamped || tiles > max_tiles,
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
    // Past the tile caps the layer would lose its remaining tiles, so a sink that repeats images
    // fills it in one draw. Metered SVG tiles keep their per-tile budget.
    if grid.truncated && work.is_none() {
        let tile_rect = rect(tile_position.x, tile_position.y, tile.width, tile.height);
        let area = repeat_area(visible, tile_rect, repeat);
        if sink.fill_image_repeat(area, tile_rect, image_hash) {
            return;
        }
    }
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

fn repeat_area(visible: PhysicalRect, tile: PhysicalRect, repeat: [bool; 2]) -> PhysicalRect {
    let (x, width) = if repeat[0] {
        (visible.x, visible.width)
    } else {
        (tile.x, tile.width)
    };
    let (y, height) = if repeat[1] {
        (visible.y, visible.height)
    } else {
        (tile.y, tile.height)
    };
    intersect_rects(visible, rect(x, y, width, height))
}

fn tile_axis_range(
    origin: f32,
    tile: f32,
    start: f32,
    end: f32,
    repeat: bool,
) -> Option<(i64, u32, bool)> {
    let finite = origin.is_finite() && tile.is_finite() && start.is_finite() && end.is_finite();
    if !finite || tile <= 0.0 || end <= start {
        return None;
    }
    if !repeat {
        let overlaps = origin + tile > start && origin < end;
        return overlaps.then_some((0, 1, false));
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
    let clamped = count > MAX_TILES_PER_AXIS as f32;
    let count = count.clamp(1.0, MAX_TILES_PER_AXIS as f32);
    Some((start_index, count as u32, clamped))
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
    /// Sizes of all pieces of each inline box of this fragment, added up on first use.
    pub inline_piece_totals: InlinePieceTotals,
    pub selection: Option<&'a SelectedTexts>,
}

impl LinePaintContext<'_> {
    fn pseudo_box(&self, box_id: Option<BoxId>) -> Option<PseudoBox> {
        BoxStyles::new(self.doc?, self.provider).pseudo_box(box_id?)
    }
}

/// Paint line-box text, inline decorations, and text decorations for `frag`.
#[allow(clippy::too_many_arguments)]
pub fn paint_line_boxes<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
    text_color: Rgba8,
    opacity: f32,
    decoration: Option<TextDecorationSpec>,
    glyph_scratch: &mut Vec<PaintGlyph>,
    line_cache: Option<&LineCache<'_>>,
) {
    let ctx = LinePaintContext {
        doc: None,
        frag_node: view.node(piece),
        abs_origin,
        text_color,
        opacity,
        decoration,
        viewport_clip: rect(-1.0e7, -1.0e7, 2.0e7, 2.0e7),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut layer_budget = crate::DEFAULT_MAX_LAYERS as usize;
    paint_line_boxes_with_context(
        sink,
        view,
        piece,
        &ctx,
        &mut layer_budget,
        glyph_scratch,
        line_cache,
    );
}

/// Convert a record line's items to the line items paint reads.
fn record_line_items(
    record: wave_layout::view::ViewLines,
) -> (Vec<(LineBox, Vec<LineItem>)>, Vec<FragmentGlyph>) {
    let glyphs = record.glyphs;
    let lines = record
        .lines
        .into_iter()
        .map(|line| {
            let items = line.items.into_iter().map(view_item).collect();
            let line_box = LineBox {
                rect: line.rect,
                baseline: line.baseline,
                ascent: line.ascent,
                descent: line.descent,
                central_baseline: line.central_baseline,
                ..Default::default()
            };
            (line_box, items)
        })
        .collect();
    (lines, glyphs)
}

fn view_item(item: ViewItem) -> LineItem {
    match item {
        ViewItem::TextRun {
            node,
            generated_by,
            font_id,
            font_size_px,
            glyph_start,
            glyph_len,
            source_start,
            source_end,
            x,
            y,
            width,
            is_rtl,
            vertical,
        } => LineItem::TextRun {
            node_id: node,
            generated_by,
            font_id,
            font_size_px,
            glyph_start,
            glyph_len,
            source_start,
            source_end,
            x,
            y,
            width,
            is_rtl,
            is_vertical: vertical,
        },
        ViewItem::Decoration {
            node,
            generated_by,
            rect,
            margin_offset_x,
            opacity,
            cut_start,
            cut_end,
            before,
        } => LineItem::InlineBoxDecoration {
            node_id: node,
            generated_by,
            rect,
            margin_offset_x,
            opacity,
            cut_start,
            cut_end,
            before,
        },
        ViewItem::Atomic { piece, x, y } => LineItem::AtomicBox {
            fragment_id: piece.into(),
            x,
            y,
        },
    }
}

/// Paint line boxes with document-backed per-run colors, decorations, and spans.
fn flat_depth(doc: &Document, node: NodeId) -> usize {
    let mut depth = 0usize;
    let mut current = flat_parent(doc, node);
    while let Some(id) = current {
        depth += 1;
        current = flat_parent(doc, id);
    }
    depth
}

/// How deep an inline box is nested, since an inner box paints over the boxes around it. A
/// pseudo-element's box is one level inside its element, or innermost for a first letter.
fn decoration_depth(
    ctx: &LinePaintContext<'_>,
    node_id: Option<NodeId>,
    generated_by: Option<BoxId>,
    cache: &mut LineInlineCache,
) -> usize {
    let Some(doc) = ctx.doc else {
        return 0;
    };
    if let Some(node) = node_id {
        return cached_flat_depth(cache, doc, node);
    }
    let source = generated_by.and_then(|id| ctx.provider?.pseudo_box(id));
    source.map_or(0, |source| {
        if source.pseudo.is_first_letter() {
            return usize::MAX;
        }
        cached_flat_depth(cache, doc, source.origin) + 1
    })
}

fn cached_flat_depth(cache: &mut LineInlineCache, doc: &Document, node: NodeId) -> usize {
    if let Some(&depth) = cache.depths.get(&node) {
        return depth;
    }
    let depth = flat_depth(doc, node);
    cache.depths.insert(node, depth);
    depth
}

/// How far a blur carries past the box it blurs, as the damage walk measures it.
const LINE_CULL_SHADOW_REACH: f32 = 2.5;
/// Synthetic oblique leans this share of a glyph's height to the right.
const LINE_CULL_SLANT: f32 = 0.25;

#[derive(Clone, Debug, Default, PartialEq)]
struct LineCullCache {
    fonts: FxHashMap<(u32, u32), Option<[f32; 4]>>,
    runs: FxHashMap<(Option<NodeId>, Option<BoxId>, u32), Option<f32>>,
    filters: FxHashMap<NodeId, bool>,
}

impl LineCullCache {
    fn clear(&mut self) {
        self.fonts.clear();
        self.runs.clear();
        self.filters.clear();
    }
}

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    rect(x0, y0, x1 - x0, y1 - y0)
}

fn inflate_rect(bounds: PhysicalRect, reach: f32) -> PhysicalRect {
    if !reach.is_finite() || reach <= 0.0 {
        return bounds;
    }
    rect(
        bounds.x - reach,
        bounds.y - reach,
        bounds.width + 2.0 * reach,
        bounds.height + 2.0 * reach,
    )
}

fn finite_rect(rect: PhysicalRect) -> Option<PhysicalRect> {
    let finite = rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite();
    finite.then_some(rect)
}

fn has_effects_filter(cv: &ComputedValues) -> bool {
    let effects = cv.get_effects();
    !effects.filter.0.is_empty() || !effects.backdrop_filter.0.is_empty()
}

fn inline_chain_has_filter(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    start: NodeId,
    cache: &mut LineCullCache,
) -> Option<bool> {
    if let Some(&has) = cache.filters.get(&start) {
        return Some(has);
    }
    let mut current = Some(start);
    let mut has = false;
    while let Some(id) = current {
        if Some(id) == ctx.frag_node {
            break;
        }
        let (inline_level, filter) = doc.with_computed_style(id, |cv| {
            if cv.get_box().display.is_contents() {
                return (true, false);
            }
            if !is_inline_level_style(cv) {
                return (false, false);
            }
            (true, has_effects_filter(cv))
        })?;
        has |= filter;
        if !inline_level {
            break;
        }
        current = flat_parent(doc, id);
    }
    cache.filters.insert(start, has);
    Some(has)
}

fn run_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    item: &LineItem,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let LineItem::TextRun {
        node_id,
        generated_by,
        font_size_px,
        ..
    } = item
    else {
        return None;
    };
    let key = (*node_id, *generated_by, font_size_px.to_bits());
    if let Some(&reach) = cache.runs.get(&key) {
        return reach;
    }
    let reach = compute_run_cull_reach(ctx, doc, *node_id, *generated_by, *font_size_px, cache);
    cache.runs.insert(key, reach);
    reach
}

fn compute_run_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    node_id: Option<NodeId>,
    generated_by: Option<BoxId>,
    font_size_px: f32,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let pseudo = generated_by.and_then(|box_id| {
        let source = ctx.provider?.generating_pseudo(box_id)?;
        Some((source.origin, source.style(doc)))
    });
    let start = node_id
        .or_else(|| pseudo.as_ref().map(|(origin, _)| *origin))
        .or(ctx.frag_node)?;
    let pseudo_style = pseudo.as_ref().and_then(|(_, style)| style.clone());
    if pseudo_style.as_deref().is_some_and(has_effects_filter) {
        return None;
    }
    let element = resolve_element_node(doc, start)?;
    if inline_chain_has_filter(ctx, doc, element, cache)? {
        return None;
    }
    let reach_for = |cv: &ComputedValues| {
        let mut reach = 0.0_f32;
        for shadow in extract_text_shadows(cv) {
            reach = reach
                .max(shadow.dx.hypot(shadow.dy) + LINE_CULL_SHADOW_REACH * shadow.blur.max(0.0));
        }
        if let Some(spec) = extract_text_decoration(cv, font_size_px) {
            reach = reach.max(font_size_px + 2.0 * spec.thickness);
        }
        reach
    };
    match pseudo_style.as_deref() {
        Some(cv) => Some(reach_for(cv)),
        None => doc.with_computed_style(element, reach_for),
    }
}

fn font_bounds_cached(
    ctx: &LinePaintContext<'_>,
    cache: &mut LineCullCache,
    font_id: u32,
    font_size_px: f32,
) -> Option<[f32; 4]> {
    let key = (font_id, font_size_px.to_bits());
    if let Some(bounds) = cache.fonts.get(&key) {
        return *bounds;
    }
    let bounds = ctx.provider?.font_ink_bounds(font_id, font_size_px);
    cache.fonts.insert(key, bounds);
    bounds
}

/// The advance total and the smallest and largest glyph offsets of a run. Every
/// advance must be finite and non-negative, and an offset bound must be finite: a run
/// of only non-finite offsets has no bounds. Selects in place of `f32::min`/`max` keep
/// the loop vectorizable: NaN offsets are ignored, as the float minimum ignores them.
fn run_extent(glyphs: &[FragmentGlyph]) -> Option<(f32, f32, f32, f32, f32)> {
    let (mut total, mut min_x, mut max_x) = (0.0_f32, f32::INFINITY, f32::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut bad = false;
    for glyph in glyphs {
        bad |= !glyph.advance.is_finite() | (glyph.advance < 0.0);
        total += glyph.advance;
        if glyph.x_offset < min_x {
            min_x = glyph.x_offset;
        }
        if glyph.x_offset > max_x {
            max_x = glyph.x_offset;
        }
        if glyph.y_offset < min_y {
            min_y = glyph.y_offset;
        }
        if glyph.y_offset > max_y {
            max_y = glyph.y_offset;
        }
    }
    if bad || !total.is_finite() || !min_x.is_finite() || !min_y.is_finite() {
        return None;
    }
    Some((total, min_x, max_x, min_y, max_y))
}

fn text_run_geometry_bounds(
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    line: &LineBox,
    item: &LineItem,
    cache: &mut LineCullCache,
) -> Option<PhysicalRect> {
    let LineItem::TextRun {
        font_id,
        font_size_px,
        glyph_start,
        glyph_len,
        x,
        y,
        width,
        is_vertical,
        ..
    } = item
    else {
        return None;
    };
    let mut bounds = text_run_rect(ctx, line, item);
    let start = *glyph_start as usize;
    let end = start.checked_add(*glyph_len as usize)?;
    let glyphs = view.glyphs().get(start..end).unwrap_or(&[]);
    if !glyphs.is_empty() {
        let (total, min_x, max_x, min_y, max_y) = run_extent(glyphs)?;
        let [fx0, fy0, fx1, fy1] = font_bounds_cached(ctx, cache, *font_id, *font_size_px)?;
        let span = total.max(width.max(0.0));
        let lean = LINE_CULL_SLANT * fy1.max(-fy0).max(0.0);
        let ink = if *is_vertical {
            let bx = snap_to_pixel(
                ctx.abs_origin.x + vertical_baseline_x(ctx, line, *font_id, *font_size_px),
            );
            let by = ctx.abs_origin.y + *y;
            let x0 = bx - max_y + fy0;
            let x1 = bx - min_y + fy1;
            let y0 = by + min_x + fx0 - lean;
            let y1 = by + span + max_x + fx1 + lean;
            rect(x0, y0, x1 - x0, y1 - y0)
        } else {
            let baseline = snap_to_pixel(ctx.abs_origin.y + line.rect.y + line.baseline);
            let run_x = ctx.abs_origin.x + *x;
            let x0 = run_x + min_x + fx0 - lean;
            let x1 = run_x + span + max_x + fx1 + lean;
            let y0 = baseline + min_y - fy1;
            let y1 = baseline + max_y - fy0;
            rect(x0, y0, x1 - x0, y1 - y0)
        };
        bounds = union_rect(bounds, ink);
    }
    finite_rect(bounds)
}

fn decoration_geometry_bounds(ctx: &LinePaintContext<'_>, item: &LineItem) -> Option<PhysicalRect> {
    let LineItem::InlineBoxDecoration {
        rect: local,
        margin_offset_x,
        ..
    } = item
    else {
        return None;
    };
    finite_rect(decoration_target(ctx, *local, *margin_offset_x))
}

fn decoration_cull_reach(
    ctx: &LinePaintContext<'_>,
    doc: &Document,
    item: &LineItem,
    cache: &mut LineCullCache,
) -> Option<f32> {
    let LineItem::InlineBoxDecoration {
        rect: local,
        margin_offset_x,
        node_id,
        generated_by,
        ..
    } = item
    else {
        return None;
    };
    let target = decoration_target(ctx, *local, *margin_offset_x);
    let pseudo = generated_by.and_then(|id| ctx.pseudo_box(Some(id)));
    let (origin, pseudo_style) = match pseudo {
        Some(pseudo) => (pseudo.origin, Some(pseudo.style)),
        None => (resolve_element_node(doc, (*node_id)?)?, None),
    };
    if pseudo_style.as_deref().is_some_and(has_effects_filter) {
        return None;
    }
    if inline_chain_has_filter(ctx, doc, origin, cache)? {
        return None;
    }
    let reach_for = |cv: &ComputedValues| {
        let mut reach = 0.0_f32;
        let radii = [CornerRadius::ZERO; 4];
        for shadow in crate::style_extract::extract_box_shadows(cv, target, radii) {
            if !shadow.inset {
                reach = reach.max(
                    shadow.offset_x.hypot(shadow.offset_y)
                        + shadow.spread_radius.max(0.0)
                        + LINE_CULL_SHADOW_REACH * shadow.blur_radius.max(0.0),
                );
            }
        }
        if let Some(outline) = crate::style_extract::extract_outline(cv) {
            reach = reach.max(outline.width + outline.offset.abs());
        }
        let border = computed_border_widths(cv);
        reach.max(
            border
                .top
                .max(border.right)
                .max(border.bottom)
                .max(border.left),
        )
    };
    match pseudo_style.as_deref() {
        Some(cv) => Some(reach_for(cv)),
        None => doc.with_computed_style(origin, reach_for),
    }
}

fn line_is_outside<S: PaintSink>(
    sink: &S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    line: &LineBox,
    items: &[LineItem],
    cache: &mut LineCullCache,
) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    let line_rect = rect(
        ctx.abs_origin.x + line.rect.x,
        ctx.abs_origin.y + line.rect.y,
        line.rect.width,
        line.rect.height,
    );
    if !sink.bounds_outside(line_rect) {
        return false;
    }
    if sink.omits_lines_outside() {
        return true;
    }
    let mut geometry = line_rect;
    for item in items {
        match item {
            LineItem::TextRun { .. } if !item.is_newline() => {
                let Some(bounds) = text_run_geometry_bounds(ctx, view, line, item, cache) else {
                    return false;
                };
                geometry = union_rect(geometry, bounds);
            }
            LineItem::InlineBoxDecoration { .. } => {
                let Some(bounds) = decoration_geometry_bounds(ctx, item) else {
                    return false;
                };
                geometry = union_rect(geometry, bounds);
            }
            _ => {}
        }
    }
    let Some(geometry) = finite_rect(geometry) else {
        return false;
    };
    if !sink.bounds_outside(geometry) {
        return false;
    }
    let mut reach = 0.0_f32;
    for item in items {
        let item_reach = match item {
            LineItem::TextRun { .. } if !item.is_newline() => run_cull_reach(ctx, doc, item, cache),
            LineItem::TextRun { .. } => Some(0.0),
            LineItem::InlineBoxDecoration { .. } => decoration_cull_reach(ctx, doc, item, cache),
            LineItem::AtomicBox { .. } => Some(0.0),
        };
        let Some(item_reach) = item_reach else {
            return false;
        };
        reach = reach.max(item_reach);
    }
    if reach <= 0.0 {
        return true;
    }
    let Some(expanded) = finite_rect(inflate_rect(geometry, reach)) else {
        return false;
    };
    sink.bounds_outside(expanded)
}

/// Reusable per-line-box scratch kept on the painter across fragments.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineScratch {
    decorations: Vec<(usize, usize)>,
    cull_cache: LineCullCache,
    line_cache: LineInlineCache,
    style_cache: FxHashMap<(Option<NodeId>, Option<BoxId>, u32), Option<ResolvedTextRunStyle>>,
}

/// Paint line-box text using a fresh scratch; prefer the scratch variant in hot loops.
#[allow(clippy::too_many_arguments)]
pub fn paint_line_boxes_with_context<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    fragment: Piece,
    ctx: &LinePaintContext<'_>,
    layer_budget: &mut usize,
    glyph_scratch: &mut Vec<PaintGlyph>,
    record_cache: Option<&LineCache<'_>>,
) {
    let mut scratch = LineScratch::default();
    paint_line_boxes_with_scratch(
        sink,
        view,
        fragment,
        ctx,
        layer_budget,
        glyph_scratch,
        &mut scratch,
        record_cache,
    );
}

/// Paint line-box text reusing the painter's line scratch.
#[allow(clippy::too_many_arguments)]
pub fn paint_line_boxes_with_scratch<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    fragment: Piece,
    ctx: &LinePaintContext<'_>,
    layer_budget: &mut usize,
    glyph_scratch: &mut Vec<PaintGlyph>,
    scratch: &mut LineScratch,
    record_cache: Option<&LineCache<'_>>,
) {
    let frag_box_id = view.box_id(fragment);
    let record = record_cache
        .and_then(|cache| view.record_lines(fragment, cache))
        .map(record_line_items);
    let glyphs = record
        .as_ref()
        .map_or(&[][..], |(_, glyphs)| glyphs.as_slice());
    let view = if record.is_some() {
        view.with_glyphs(glyphs)
    } else {
        view
    };
    if let Some((lines, _)) = &record {
        let _ = ctx.inline_piece_totals.get_or_init(|| {
            let mut totals: HashMap<InlineBoxKey, PhysicalSize> = HashMap::new();
            for (_, items) in lines {
                for item in items {
                    let LineItem::InlineBoxDecoration {
                        node_id,
                        generated_by,
                        rect,
                        ..
                    } = item
                    else {
                        continue;
                    };
                    let total = totals.entry((*node_id, *generated_by)).or_default();
                    total.width += rect.width.max(0.0);
                    total.height += rect.height.max(0.0);
                }
            }
            totals
        });
    }
    let frag_node = view.node(fragment);
    let opacity = ctx.opacity.clamp(0.0, 1.0);
    let mut last_generated = None;
    let (wants_text, mut last_source) = (sink.wants_text_run_hint(), None);
    let mut decorations = std::mem::take(&mut scratch.decorations);
    decorations.clear();
    let mut cull_cache = std::mem::take(&mut scratch.cull_cache);
    cull_cache.clear();
    let mut line_cache = std::mem::take(&mut scratch.line_cache);
    line_cache.clear();
    let mut style_cache = std::mem::take(&mut scratch.style_cache);
    style_cache.clear();
    let mut fragment_lines = view.lines_with_items(fragment);
    let mut record_index = 0usize;
    loop {
        let next = match &record {
            Some((lines, _)) => lines
                .get(record_index)
                .map(|(line, items)| (line, items.as_slice())),
            None => fragment_lines.next(),
        };
        let Some((line, items)) = next else {
            break;
        };
        record_index += 1;
        if line_is_outside(sink, ctx, view, line, items, &mut cull_cache) {
            continue;
        }
        decorations.clear();
        line_cache.decorations.clear();
        line_cache.steps.clear();
        line_cache.line_rect = line_bounds(ctx, line);
        for (index, item) in items.iter().enumerate() {
            if let LineItem::InlineBoxDecoration {
                node_id,
                generated_by,
                rect: local,
                margin_offset_x,
                ..
            } = item
            {
                if let Some(id) = node_id {
                    line_cache.decorations.entry(*id).or_insert_with(|| {
                        rect(
                            ctx.abs_origin.x + local.x + margin_offset_x,
                            ctx.abs_origin.y + local.y,
                            local.width,
                            local.height,
                        )
                    });
                }
                decorations.push((
                    decoration_depth(ctx, *node_id, *generated_by, &mut line_cache),
                    index,
                ));
            }
        }
        // The tuple is already the sort key and `index` is unique.
        if decorations.len() > 1 {
            sort_keyed(&mut decorations, &mut |&(depth, index)| (depth, index));
        }
        for &(_, index) in &decorations {
            if let LineItem::InlineBoxDecoration {
                rect: local,
                margin_offset_x,
                opacity: item_opacity,
                node_id,
                generated_by,
                cut_start,
                cut_end,
                before,
            } = &items[index]
            {
                let target = decoration_target(ctx, *local, *margin_offset_x);
                let piece = InlinePiece {
                    cut_start: *cut_start,
                    cut_end: *cut_end,
                    before: *before,
                };
                if let Some(pseudo) = ctx.pseudo_box(*generated_by) {
                    paint_pseudo_inline_box(
                        sink,
                        ctx,
                        view,
                        fragment,
                        &mut line_cache,
                        &pseudo,
                        *generated_by,
                        target,
                        layer_budget,
                        piece,
                    );
                    continue;
                }
                let effects = (*node_id).map_or_else(Vec::new, |id| {
                    inline_effect_specs(ctx, id, Some(id), Some(target), None, &mut line_cache)
                });
                let parent = node_id.and_then(|id| flat_parent(ctx.doc?, id));
                let ancestor_opacity =
                    inline_ancestor_opacity(ctx, parent, &mut line_cache.opacity);
                let alpha = (*item_opacity * ancestor_opacity * opacity).clamp(0.0, 1.0);
                paint_with_inline_effects(sink, &effects, layer_budget, &mut |sink| {
                    paint_inline_decoration(
                        sink, ctx, view, fragment, *node_id, target, alpha, piece,
                    );
                });
            }
        }
        for item in items {
            if matches!(item, LineItem::TextRun { .. }) && !item.is_newline() {
                let generated = generated_text_for(ctx, frag_box_id, item, &mut last_generated);
                let LineItem::TextRun {
                    node_id,
                    generated_by,
                    font_size_px,
                    ..
                } = item
                else {
                    continue;
                };
                let key = (*node_id, *generated_by, font_size_px.to_bits());
                let resolved = style_cache
                    .entry(key)
                    .or_insert_with(|| resolve_text_run_style(ctx, generated, item));
                if let Some(style) = resolved.as_ref() {
                    let effects = text_run_effects(ctx, line, item, generated, &mut line_cache);
                    let inline_pseudo = generated.filter(|text| !text.owns_fragment);
                    let (doc, selection) = (ctx.doc, ctx.selection);
                    let source = source_text(doc, selection, item, wants_text, &mut last_source);
                    let decorations = &line_cache.decorations;
                    let clip_text = &mut line_cache.clip_text;
                    paint_with_inline_effects(sink, &effects, layer_budget, &mut |sink| {
                        if let Some(text) = inline_pseudo {
                            sink.begin_pseudo(text.origin, None);
                        }
                        paint_text_run(
                            sink,
                            view,
                            fragment,
                            frag_node,
                            decorations,
                            line,
                            item,
                            ctx,
                            style,
                            generated,
                            source,
                            glyph_scratch,
                            clip_text,
                        );
                        if inline_pseudo.is_some() {
                            sink.end_pseudo();
                        }
                    });
                }
            }
        }
    }
    scratch.decorations = decorations;
    scratch.cull_cache = cull_cache;
    scratch.line_cache = line_cache;
    scratch.style_cache = style_cache;
}

fn decoration_target(
    ctx: &LinePaintContext<'_>,
    local: PhysicalRect,
    margin_offset_x: f32,
) -> PhysicalRect {
    let x = ctx.abs_origin.x + local.x + margin_offset_x;
    rect(x, ctx.abs_origin.y + local.y, local.width, local.height).pixel_snapped()
}

fn text_run_effects(
    ctx: &LinePaintContext<'_>,
    line: &LineBox,
    item: &LineItem,
    generated: Option<&GeneratedText>,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let LineItem::TextRun { node_id, .. } = item else {
        return Vec::new();
    };
    let run_rect = text_run_rect(ctx, line, item);
    let Some(text) = generated else {
        return node_id.map_or_else(Vec::new, |node| {
            inline_effect_specs(ctx, node, None, None, Some(run_rect), cache)
        });
    };
    // The box of a pseudo-element with its own fragment already sits in its effect scope.
    // An inline one has no scope, so each of its runs carries the effects.
    if text.owns_fragment {
        return Vec::new();
    }
    let cv = text.style.as_deref();
    let start = node_id.unwrap_or(text.origin);
    pseudo_effect_specs(ctx, start, cv, run_rect, cache)
}

fn pseudo_effect_specs(
    ctx: &LinePaintContext<'_>,
    origin: NodeId,
    cv: Option<&ComputedValues>,
    rect: PhysicalRect,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let mut specs = inline_effect_specs(ctx, origin, None, None, Some(rect), cache);
    if let Some((doc, cv)) = ctx.doc.zip(cv.filter(|cv| inline_element_has_effects(cv))) {
        specs.push(extract_inline_effect_spec(cv, doc, rect));
    }
    specs
}

fn vertical_baseline_x(
    ctx: &LinePaintContext<'_>,
    line: &LineBox,
    font_id: u32,
    font_size_px: f32,
) -> f32 {
    let shift = if line.central_baseline {
        ctx.provider
            .and_then(|provider| provider.rounded_font_metrics(font_id, font_size_px))
            .map_or(0.0, |(ascent, descent)| (ascent - descent) * 0.5)
    } else {
        0.0
    };
    line.rect.x + line.rect.width - (line.baseline + shift)
}

fn text_run_rect(ctx: &LinePaintContext<'_>, line: &LineBox, item: &LineItem) -> PhysicalRect {
    let LineItem::TextRun {
        x,
        y,
        width,
        font_id,
        font_size_px,
        is_vertical,
        ..
    } = item
    else {
        return rect(0.0, 0.0, 0.0, 0.0);
    };
    let height = positive_or(*font_size_px, line.rect.height);
    if *is_vertical {
        let bx = ctx.abs_origin.x + vertical_baseline_x(ctx, line, *font_id, *font_size_px);
        rect(
            bx - height * 0.2,
            ctx.abs_origin.y + *y,
            height,
            width.max(0.0),
        )
    } else {
        let top = ctx.abs_origin.y + line.rect.y + line.baseline - height * 0.8;
        rect(ctx.abs_origin.x + *x, top, width.max(0.0), height)
    }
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

/// The opacity of the box `cv` generates. `display: contents` generates none, so the opacity of
/// a slot does not reach the text assigned to it.
fn box_opacity(cv: &ComputedValues) -> f32 {
    if cv.get_box().display.is_contents() {
        return 1.0;
    }
    cv.get_effects().opacity.clamp(0.0, 1.0)
}

#[derive(Clone, Debug, Default, PartialEq)]
struct LineInlineCache {
    decorations: FxHashMap<NodeId, PhysicalRect>,
    line_rect: Option<PhysicalRect>,
    steps: FxHashMap<NodeId, InlineEffectStep>,
    terminal_steps: FxHashMap<NodeId, InlineEffectStep>,
    effect_chains: FxHashMap<NodeId, ()>,
    opacity: FxHashMap<NodeId, f32>,
    depths: FxHashMap<NodeId, usize>,
    clip_text: FxHashMap<NodeId, bool>,
    walked: Vec<NodeId>,
}

impl LineInlineCache {
    fn clear(&mut self) {
        self.decorations.clear();
        self.line_rect = None;
        self.steps.clear();
        self.terminal_steps.clear();
        self.effect_chains.clear();
        self.opacity.clear();
        self.depths.clear();
        self.clip_text.clear();
        self.walked.clear();
    }
}

fn inline_ancestor_opacity(
    ctx: &LinePaintContext<'_>,
    nearest: Option<NodeId>,
    cache: &mut FxHashMap<NodeId, f32>,
) -> f32 {
    let Some(doc) = ctx.doc else {
        return 1.0;
    };
    let root = doc.root();
    let Some(id) = nearest else {
        return 1.0;
    };
    if id == root || Some(id) == ctx.frag_node {
        return 1.0;
    }
    if let Some(&value) = cache.get(&id) {
        return value.clamp(0.0, 1.0);
    }
    let mut path: Vec<(NodeId, f32, bool)> = Vec::new();
    let mut base = 1.0_f32;
    let mut current = Some(id);
    while let Some(cur) = current {
        if cur == root || Some(cur) == ctx.frag_node {
            break;
        }
        if let Some(&value) = cache.get(&cur) {
            base = value;
            break;
        }
        let Some((value, boundary)) = doc.with_computed_style(cur, |cv| {
            let boundary = is_decoration_boundary(cv, doc, cur) || is_item_container(cv);
            (box_opacity(cv), boundary)
        }) else {
            break;
        };
        path.push((cur, value, boundary));
        if boundary {
            break;
        }
        current = flat_parent(doc, cur);
    }
    let mut running = base;
    for &(node, value, boundary) in path.iter().rev() {
        running = if boundary { value } else { value * running };
        cache.insert(node, running);
    }
    running.clamp(0.0, 1.0)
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
    !display.is_none() && display.outside() == DisplayOutside::Inline
}

#[derive(Clone, Debug, PartialEq)]
enum InlineEffectStep {
    Stop,
    Continue,
    Apply(EffectLayerSpec),
}

fn inline_effect_step(
    doc: &Document,
    id: NodeId,
    candidate_rect: PhysicalRect,
) -> Option<InlineEffectStep> {
    doc.with_computed_style(id, |cv| {
        if cv.get_box().display.is_contents() {
            return InlineEffectStep::Continue;
        }
        if !is_inline_level_style(cv) {
            return InlineEffectStep::Stop;
        }
        if !inline_element_has_effects(cv) {
            return InlineEffectStep::Continue;
        }
        InlineEffectStep::Apply(crate::style_extract::extract_inline_effect_spec(
            cv,
            doc,
            candidate_rect,
        ))
    })
}

fn cached_inline_effect_step(
    cache: &mut LineInlineCache,
    doc: &Document,
    id: NodeId,
    candidate_rect: PhysicalRect,
) -> Option<InlineEffectStep> {
    if let Some(found) = cache
        .terminal_steps
        .get(&id)
        .or_else(|| cache.steps.get(&id))
    {
        return Some(found.clone());
    }
    let step = inline_effect_step(doc, id, candidate_rect);
    if let Some(found) = step.as_ref() {
        match found {
            InlineEffectStep::Apply(_) => {
                cache.steps.insert(id, found.clone());
            }
            _ => {
                cache.terminal_steps.insert(id, found.clone());
            }
        }
    }
    step
}

fn inline_effect_specs(
    ctx: &LinePaintContext<'_>,
    start_node: NodeId,
    own_node: Option<NodeId>,
    own_rect: Option<PhysicalRect>,
    run_rect: Option<PhysicalRect>,
    cache: &mut LineInlineCache,
) -> Vec<EffectLayerSpec> {
    let mut specs = Vec::new();
    let Some(doc) = ctx.doc else {
        return specs;
    };
    if cache.effect_chains.contains_key(&start_node) {
        return specs;
    }
    let Some(start) = resolve_element_node(doc, start_node) else {
        return specs;
    };
    let mut current = Some(start);
    let mut any_effect = false;
    let mut exhaustive = true;
    cache.walked.clear();
    while let Some(id) = current {
        if Some(id) == ctx.frag_node {
            break;
        }
        let own = own_rect.filter(|_| own_node == Some(id));
        let candidate_rect = match own {
            Some(rect) => rect,
            None => {
                if let Some(found) = cache.decorations.get(&id).copied() {
                    found
                } else if let Some(found) = cache.line_rect {
                    found
                } else if let Some(found) = run_rect {
                    found
                } else {
                    exhaustive = false;
                    break;
                }
            }
        };
        let fixed =
            own.is_none() && (cache.decorations.contains_key(&id) || cache.line_rect.is_some());
        let step = if fixed {
            cached_inline_effect_step(cache, doc, id, candidate_rect)
        } else {
            inline_effect_step(doc, id, candidate_rect)
        };
        match step {
            Some(InlineEffectStep::Apply(spec)) => {
                any_effect = true;
                specs.push(spec);
                current = flat_parent(doc, id);
            }
            Some(InlineEffectStep::Stop) | None => {
                cache.walked.push(id);
                break;
            }
            Some(InlineEffectStep::Continue) => {
                cache.walked.push(id);
                current = flat_parent(doc, id);
            }
        }
    }
    if !any_effect && exhaustive {
        cache.effect_chains.insert(start_node, ());
        for index in 0..cache.walked.len() {
            let id = cache.walked[index];
            cache.effect_chains.insert(id, ());
        }
    }
    specs.reverse();
    specs
}

fn paint_with_inline_effects<S: PaintSink>(
    sink: &mut S,
    effects: &[EffectLayerSpec],
    layer_budget: &mut usize,
    paint: &mut dyn FnMut(&mut S),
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

/// An element, or the box of a pseudo-element.
pub type InlineBoxKey = (Option<NodeId>, Option<BoxId>);

pub type InlinePieceTotals = OnceCell<HashMap<InlineBoxKey, PhysicalSize>>;

/// The cut ends of an inline box piece and how much of the box comes before it.
#[derive(Clone, Copy, Default)]
struct InlinePiece {
    cut_start: bool,
    cut_end: bool,
    before: f32,
}

/// The border and radii a piece keeps after its cut ends lose their sides.
struct InlinePieceEdges {
    cut: PhysicalEdges,
    border: PhysicalEdges,
    radii: [CornerRadius; 4],
}

fn inline_axis(cv: &ComputedValues) -> (WritingMode, Direction) {
    let box_style = cv.get_inherited_box();
    let mode = match *box_style.get_writing_mode() {
        style::values::computed::WritingModeProperty::HorizontalTb => WritingMode::HorizontalTb,
        style::values::computed::WritingModeProperty::VerticalRl => WritingMode::VerticalRl,
        style::values::computed::WritingModeProperty::VerticalLr => WritingMode::VerticalLr,
        style::values::computed::WritingModeProperty::SidewaysRl => WritingMode::SidewaysRl,
        style::values::computed::WritingModeProperty::SidewaysLr => WritingMode::SidewaysLr,
    };
    let direction = match *box_style.get_direction() {
        style::values::computed::DirectionProperty::Ltr => Direction::Ltr,
        style::values::computed::DirectionProperty::Rtl => Direction::Rtl,
    };
    (mode, direction)
}

fn inline_piece_edges(
    cv: &ComputedValues,
    target: PhysicalRect,
    piece: InlinePiece,
    border: PhysicalEdges,
) -> InlinePieceEdges {
    let (mode, direction) = inline_axis(cv);
    let side = |on: bool| if on { 1.0 } else { 0.0 };
    let cut = LogicalEdges {
        inline_start: side(piece.cut_start),
        inline_end: side(piece.cut_end),
        block_start: 0.0,
        block_end: 0.0,
    }
    .to_physical(mode, direction);
    let mut border = border;
    let mut radii = border_radii(cv, target);
    if cut.top > 0.0 {
        border.top = 0.0;
        radii[0] = CornerRadius::ZERO;
        radii[1] = CornerRadius::ZERO;
    }
    if cut.right > 0.0 {
        border.right = 0.0;
        radii[1] = CornerRadius::ZERO;
        radii[2] = CornerRadius::ZERO;
    }
    if cut.bottom > 0.0 {
        border.bottom = 0.0;
        radii[2] = CornerRadius::ZERO;
        radii[3] = CornerRadius::ZERO;
    }
    if cut.left > 0.0 {
        border.left = 0.0;
        radii[3] = CornerRadius::ZERO;
        radii[0] = CornerRadius::ZERO;
    }
    InlinePieceEdges { cut, border, radii }
}

fn inline_has_background_image(cv: &ComputedValues) -> bool {
    cv.get_background()
        .background_image
        .0
        .iter()
        .any(|image| !matches!(image, style::values::computed::Image::None))
}

/// Total width and height of the pieces of `owner`. One scan serves the whole fragment, because
/// a long paragraph can have thousands of pieces.
fn inline_piece_total(
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    piece: Piece,
    owner: InlineBoxKey,
) -> PhysicalSize {
    let totals = ctx.inline_piece_totals.get_or_init(|| {
        let mut totals: HashMap<InlineBoxKey, PhysicalSize> = HashMap::new();
        let lines = view.lines_with_items(piece);
        for item in lines.flat_map(|(_, items)| items) {
            let LineItem::InlineBoxDecoration {
                node_id,
                generated_by,
                rect,
                ..
            } = item
            else {
                continue;
            };
            let total = totals.entry((*node_id, *generated_by)).or_default();
            total.width += rect.width.max(0.0);
            total.height += rect.height.max(0.0);
        }
        totals
    });
    totals.get(&owner).copied().unwrap_or_default()
}

fn inline_background_area(
    cv: &ComputedValues,
    target: PhysicalRect,
    before: f32,
    total: PhysicalSize,
) -> PhysicalRect {
    let (mode, direction) = inline_axis(cv);
    let start = LogicalEdges {
        inline_start: 1.0,
        inline_end: 0.0,
        block_start: 0.0,
        block_end: 0.0,
    }
    .to_physical(mode, direction);
    let mut area = target;
    if start.left > 0.0 {
        area.x = target.x - before;
        area.width = total.width;
    } else if start.right > 0.0 {
        area.x = target.x + target.width + before - total.width;
        area.width = total.width;
    } else if start.top > 0.0 {
        area.y = target.y - before;
        area.height = total.height;
    } else {
        area.y = target.y + target.height + before - total.height;
        area.height = total.height;
    }
    area
}

fn inline_shadow_clip(
    target: PhysicalRect,
    cut: PhysicalEdges,
    shadows: &[crate::BoxShadowParams],
) -> Option<PhysicalRect> {
    if !(cut.top > 0.0 || cut.right > 0.0 || cut.bottom > 0.0 || cut.left > 0.0) {
        return None;
    }
    let mut reach_x: f32 = 0.0;
    let mut reach_y: f32 = 0.0;
    for shadow in shadows.iter().filter(|shadow| !shadow.inset) {
        let blur = 2.5 * shadow.blur_radius.max(0.0);
        let spread = shadow.spread_radius.abs();
        reach_x = reach_x.max(blur + spread + shadow.offset_x.abs());
        reach_y = reach_y.max(blur + spread + shadow.offset_y.abs());
    }
    let left = if cut.left > 0.0 {
        target.x
    } else {
        target.x - reach_x
    };
    let right = if cut.right > 0.0 {
        target.x + target.width
    } else {
        target.x + target.width + reach_x
    };
    let top = if cut.top > 0.0 {
        target.y
    } else {
        target.y - reach_y
    };
    let bottom = if cut.bottom > 0.0 {
        target.y + target.height
    } else {
        target.y + target.height + reach_y
    };
    Some(rect(
        left,
        top,
        (right - left).max(0.0),
        (bottom - top).max(0.0),
    ))
}

fn outline_may_paint(cv: &ComputedValues) -> bool {
    use style::values::computed::OutlineStyle;
    use style::values::specified::BorderStyle;
    let outline = cv.get_outline();
    if outline.outline_width.0.to_f32_px() <= 0.0 {
        return false;
    }
    match outline.outline_style {
        OutlineStyle::Auto => true,
        OutlineStyle::BorderStyle(style) => {
            !matches!(style, BorderStyle::None | BorderStyle::Hidden)
        }
    }
}

fn paint_inline_outer_shadows<S: PaintSink>(
    sink: &mut S,
    cv: &ComputedValues,
    target: PhysicalRect,
    radii: [CornerRadius; 4],
    cut: PhysicalEdges,
    shadows: &[crate::BoxShadowParams],
) {
    if !shadows.iter().any(|shadow| !shadow.inset) {
        return;
    }
    let clip = inline_shadow_clip(target, cut, shadows);
    if let Some(clip) = clip {
        sink.push_clip(ClipShape::Rect(clip));
    }
    let mut work_budget = None;
    crate::borders_shadows::paint_box_shadows_with_budget(
        sink,
        target,
        crate::borders_shadows::shadow_radii(radii),
        crate::style_extract::border_corner_shapes(cv),
        shadows,
        false,
        None,
        crate::borders_shadows::OutsetShadowClip::ToBorderShape,
        &mut work_budget,
    );
    if clip.is_some() {
        sink.pop_clip();
    }
}

fn paint_inline_inset_shadows<S: PaintSink>(
    sink: &mut S,
    cv: &ComputedValues,
    target: PhysicalRect,
    edges: &InlinePieceEdges,
    shadows: &[crate::BoxShadowParams],
) {
    if !shadows.iter().any(|shadow| shadow.inset) {
        return;
    }
    let border = edges.border;
    let padding = PhysicalRect {
        x: target.x + border.left,
        y: target.y + border.top,
        width: (target.width - border.left - border.right).max(0.0),
        height: (target.height - border.top - border.bottom).max(0.0),
    };
    let padding_radii =
        crate::style_extract::padding_clip_elliptical_radii_from(edges.radii, border);
    let mut work_budget = None;
    crate::borders_shadows::paint_box_shadows_with_budget(
        sink,
        padding,
        crate::borders_shadows::shadow_radii(padding_radii),
        crate::style_extract::border_corner_shapes(cv),
        shadows,
        true,
        Some(crate::elliptical_radii_xy(padding_radii)),
        crate::borders_shadows::OutsetShadowClip::ToBorderShape,
        &mut work_budget,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_inline_decoration<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    node_id: Option<NodeId>,
    target: PhysicalRect,
    alpha: f32,
    piece: InlinePiece,
) {
    if let Some(doc) = ctx.doc {
        if let Some(element) = node_id.and_then(|node| resolve_element_node(doc, node)) {
            doc.with_computed_style(element, |cv| {
                paint_inline_box(
                    sink,
                    ctx,
                    view,
                    fragment,
                    cv,
                    element,
                    Some(element),
                    None,
                    target,
                    alpha,
                    piece,
                );
            });
        }
        return;
    }
    if ctx.fragment_hidden && node_id.is_none() {
        return;
    }
    let pushed = alpha < 1.0;
    if pushed {
        sink.push_opacity(alpha);
    }
    let color = ctx.decoration.map_or(ctx.text_color, |spec| spec.color);
    sink.fill_rect(target, color);
    if pushed {
        sink.pop_opacity();
    }
}

/// Paint the box of an inline `::before` or `::after`. It has no fragment, so unlike a block
/// one its effects, opacity and mask are applied here instead of by an effect scope.
#[allow(clippy::too_many_arguments)]
fn paint_pseudo_inline_box<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    cache: &mut LineInlineCache,
    pseudo: &PseudoBox,
    generated_by: Option<BoxId>,
    target: PhysicalRect,
    layer_budget: &mut usize,
    piece: InlinePiece,
) {
    let (origin, cv) = (pseudo.origin, &*pseudo.style);
    let effects = pseudo_effect_specs(ctx, origin, Some(cv), target, cache);
    let ancestor_opacity = match ctx.frag_node {
        Some(_) => inline_ancestor_opacity(ctx, Some(origin), &mut cache.opacity),
        None => 1.0,
    };
    let alpha = cv.get_effects().opacity * ancestor_opacity * ctx.opacity;
    let mut mask = extract_mask_spec(
        cv,
        Some(origin),
        target,
        target,
        target,
        border_radii(cv, target),
        computed_border_widths(cv),
        PhysicalEdges::default(),
        ctx.provider,
    );
    paint_with_inline_effects(sink, &effects, layer_budget, &mut |sink| {
        sink.begin_pseudo(origin, mask.take());
        paint_inline_box(
            sink,
            ctx,
            view,
            fragment,
            cv,
            origin,
            None,
            generated_by,
            target,
            alpha.clamp(0.0, 1.0),
            piece,
        );
        sink.end_pseudo();
    });
}

/// Paint one line's piece of an inline box styled by `cv`. `part` is the element to report the
/// drawing as, or `None` for a pseudo-element, which `element` only resolves images for.
#[allow(clippy::too_many_arguments)]
fn paint_inline_box<S: PaintSink>(
    sink: &mut S,
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    cv: &ComputedValues,
    element: NodeId,
    part: Option<NodeId>,
    generated_by: Option<BoxId>,
    target: PhysicalRect,
    alpha: f32,
    piece: InlinePiece,
) {
    if !matches!(
        cv.get_inherited_box().visibility,
        style::values::computed::Visibility::Visible
    ) {
        return;
    }
    let pushed = alpha < 1.0;
    if pushed {
        sink.push_opacity(alpha);
    }
    let has_shadows = !cv.get_effects().box_shadow.0.is_empty();
    let has_background = has_background(cv);
    let has_border_image = crate::border_image::has_border_image_source(cv);
    let border_widths = computed_border_widths(cv);
    let has_border = border_widths.top > 0.0
        || border_widths.right > 0.0
        || border_widths.bottom > 0.0
        || border_widths.left > 0.0;
    let outline = outline_may_paint(cv)
        .then(|| crate::style_extract::extract_outline(cv))
        .flatten();
    if !(has_shadows || has_background || has_border_image || has_border || outline.is_some()) {
        if pushed {
            sink.pop_opacity();
        }
        return;
    }
    let piece = if matches!(
        cv.get_border().box_decoration_break,
        style::values::computed::BoxDecorationBreak::Clone
    ) {
        InlinePiece::default()
    } else {
        piece
    };
    let edges = inline_piece_edges(cv, target, piece, border_widths);
    let shadows = if has_shadows {
        crate::style_extract::extract_box_shadows(cv, target, edges.radii)
    } else {
        Vec::new()
    };
    paint_inline_outer_shadows(sink, cv, target, edges.radii, edges.cut, &shadows);
    let cut = edges.cut.top > 0.0
        || edges.cut.right > 0.0
        || edges.cut.bottom > 0.0
        || edges.cut.left > 0.0;
    let area = (cut && has_background && inline_has_background_image(cv)).then(|| {
        let total = inline_piece_total(ctx, view, fragment, (part, generated_by));
        inline_background_area(cv, target, piece.before, total)
    });
    // The whole box, which positions the image, has both ends.
    let area_border = if area.is_some() {
        border_widths
    } else {
        edges.border
    };
    let border_rect = area.unwrap_or(target);
    let layers = if has_background {
        extract_background_layers_with_viewport(
            cv,
            Some(element),
            border_rect,
            border_rect,
            border_rect,
            edges.radii,
            area_border,
            PhysicalEdges::default(),
            ctx.provider,
            Some(ctx.viewport_clip),
        )
    } else {
        Vec::new()
    };
    if !layers.is_empty() {
        let clip = area.map(|_| {
            if edges.radii.iter().any(|radius| !radius.is_zero()) {
                ClipShape::RoundedRectElliptical {
                    rect: target,
                    radii: edges.radii,
                }
            } else {
                ClipShape::Rect(target)
            }
        });
        if let Some(clip) = clip.clone() {
            sink.push_clip(clip);
        }
        paint_backgrounds(sink, part, target, edges.radii, ctx.viewport_clip, &layers);
        if clip.is_some() {
            sink.pop_clip();
        }
    }
    paint_inline_inset_shadows(sink, cv, target, &edges, &shadows);
    let border_image_painted = if has_border_image {
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Border);
        }
        let painted = crate::border_image::paint_border_image(
            sink,
            cv,
            Some(element),
            target,
            edges.border,
            ctx.provider,
        );
        if part.is_some() {
            sink.end_part();
        }
        painted
    } else {
        false
    };
    if !border_image_painted
        && (edges.border.top > 0.0
            || edges.border.right > 0.0
            || edges.border.bottom > 0.0
            || edges.border.left > 0.0)
    {
        let spec = extract_border_spec_with_radii(cv, edges.border, edges.radii);
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Border);
        }
        crate::borders_shadows::paint_borders(sink, target, &spec);
        if part.is_some() {
            sink.end_part();
        }
    }
    if let Some(outline) = outline {
        if let Some(part) = part {
            sink.begin_part(part, PaintPartKind::Outline);
        }
        crate::borders_shadows::paint_outline(
            sink,
            target,
            edges.radii,
            outline.width,
            outline.offset,
            outline.style,
            outline.color,
        );
        if part.is_some() {
            sink.end_part();
        }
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
    doc.is_quirks_mode() && is_html_table_element(doc, node)
}

/// Whether `cv` is a container whose items paint as units of their own, so its opacity reaches
/// text through the item's fragment rather than through the text.
fn is_item_container(cv: &ComputedValues) -> bool {
    use style::values::specified::box_::DisplayInside;
    matches!(
        cv.get_box().display.inside(),
        DisplayInside::Flex
            | DisplayInside::Grid
            | DisplayInside::GridLanes
            | DisplayInside::FlowRoot
    )
}

#[derive(Clone, Debug, PartialEq)]
struct ResolvedTextRunStyle {
    color: Rgba8,
    opacity: f32,
    decorations: DecorationList,
    shadows: Vec<TextShadowSpec>,
    glyph_style: GlyphRunStyle,
    rtl_override: bool,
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

/// The pseudo-element behind generated text or a first letter. `style` is `None` when no rule
/// matches the pseudo, which then paints with what it inherits from `origin`.
struct GeneratedText {
    origin: NodeId,
    style: Option<ServoArc<ComputedValues>>,
    is_marker: bool,
    is_first_line: bool,
    owns_fragment: bool,
}

fn resolve_generated_text(
    ctx: &LinePaintContext<'_>,
    frag_box_id: Option<BoxId>,
    box_id: BoxId,
) -> Option<GeneratedText> {
    let provider = ctx.provider?;
    let source = provider.generating_pseudo(box_id)?;
    Some(GeneratedText {
        origin: source.origin,
        style: source.style(ctx.doc?),
        is_marker: source.pseudo.is_marker(),
        is_first_line: source.pseudo.is_first_line(),
        owns_fragment: frag_box_id
            .is_some_and(|frag| provider.generating_pseudo(frag) == Some(source)),
    })
}

/// Resolve the pseudo-element behind `item`, keeping the last one in `last`: a nested
/// `::first-letter` costs a cascade, and one box yields a run per font and per line.
fn generated_text_for<'a>(
    ctx: &LinePaintContext<'_>,
    frag_box_id: Option<BoxId>,
    item: &LineItem,
    last: &'a mut Option<(BoxId, Option<GeneratedText>)>,
) -> Option<&'a GeneratedText> {
    let LineItem::TextRun {
        node_id,
        generated_by,
        ..
    } = item
    else {
        return None;
    };
    let own_line = node_id.is_none().then_some(frag_box_id).flatten();
    let box_id = generated_by.or(own_line)?;
    if last.as_ref().is_none_or(|(id, _)| *id != box_id) {
        *last = Some((box_id, resolve_generated_text(ctx, frag_box_id, box_id)));
    }
    last.as_ref()?.1.as_ref()
}

fn generated_text_fill(cv: &ComputedValues) -> Rgba8 {
    let text = cv.get_inherited_text();
    resolve_color(&text._webkit_text_fill_color, &text.color)
}

/// The line `cv` draws through the text in its box. Decorations propagate through boxes and are
/// not inherited, so an element with `display: contents` draws none.
fn text_decoration_run(cv: &ComputedValues, font_size_px: f32) -> Option<DecorationRun> {
    if cv.get_box().display.is_contents() {
        return None;
    }
    extract_text_decoration(cv, font_size_px).map(|spec| DecorationRun {
        spec,
        style: decoration_style(cv.get_text().text_decoration_style),
    })
}

pub(crate) fn glyph_run_style(
    provider: Option<&dyn PaintResourceProvider>,
    cv: &ComputedValues,
) -> GlyphRunStyle {
    let (weight, font_style, stretch) = text_run_font(cv);
    let italic = font_style != FontStyle::Normal;
    let synthetic_oblique = italic
        && provider
            .is_some_and(|provider| provider.synthetic_oblique(cv, weight, font_style, stretch));
    GlyphRunStyle {
        weight,
        italic,
        synthetic_oblique,
    }
}

fn first_line_run_style(
    doc: &Document,
    element: NodeId,
    origin: NodeId,
    pseudo: &ServoArc<ComputedValues>,
) -> ServoArc<ComputedValues> {
    let is_inline = |node: NodeId| {
        doc.with_computed_style(node, |cv| {
            let display = *cv.get_box().get_display();
            display.outside() == style::values::specified::box_::DisplayOutside::Inline
                || display.is_contents()
        })
        .unwrap_or(false)
    };
    if element == origin || !is_inline(element) {
        return pseudo.clone();
    }
    let mut chain = Vec::new();
    let mut current = element;
    loop {
        let Some(parent) = flat_parent(doc, current) else {
            return pseudo.clone();
        };
        chain.push(current);
        if parent == origin || !is_inline(parent) {
            break;
        }
        current = parent;
    }
    let mut parent_style = pseudo.clone();
    for &node in chain.iter().rev() {
        let layout_parent = flat_parent(doc, node).and_then(|parent| doc.computed_style(parent));
        let Some(style) = doc.style_with_parent(node, &parent_style, layout_parent.as_ref()) else {
            return pseudo.clone();
        };
        parent_style = style;
    }
    parent_style
}

fn resolve_text_run_style(
    ctx: &LinePaintContext<'_>,
    generated: Option<&GeneratedText>,
    item: &LineItem,
) -> Option<ResolvedTextRunStyle> {
    let LineItem::TextRun {
        node_id,
        font_size_px,
        ..
    } = item
    else {
        return Some(ResolvedTextRunStyle {
            color: ctx.text_color,
            opacity: ctx.opacity,
            decorations: fallback_decorations(ctx.decoration),
            shadows: Vec::new(),
            glyph_style: GlyphRunStyle::default(),
            rtl_override: false,
        });
    };
    let rtl_override = node_id.is_some_and(|id| text_run_rtl_override(ctx, Some(id)));
    let fallback = |decorations| ResolvedTextRunStyle {
        color: ctx.text_color,
        opacity: ctx.opacity,
        decorations,
        shadows: Vec::new(),
        glyph_style: GlyphRunStyle::default(),
        rtl_override,
    };
    let Some(doc) = ctx.doc else {
        if ctx.fragment_hidden {
            return None;
        }
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    // A run with neither a DOM node nor a pseudo-element, such as an ellipsis, paints with
    // its line owner's style and visibility. A pseudo-element brings its own.
    if node_id.is_none() && generated.is_none() && ctx.fragment_hidden {
        return None;
    }
    let origin = generated.map(|text| text.origin);
    let Some(node) = node_id.or(origin).or(ctx.frag_node) else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let Some(element) = resolve_element_node(doc, node) else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    let pseudo_style: Option<ServoArc<ComputedValues>> = match generated {
        Some(text) if text.is_first_line => text
            .style
            .as_ref()
            .map(|pseudo| first_line_run_style(doc, element, text.origin, pseudo)),
        Some(text) => text.style.clone(),
        None => None,
    };
    let run_style = |cv: &ComputedValues| {
        (
            matches!(
                cv.get_inherited_box().visibility,
                style::values::computed::Visibility::Visible
            ),
            if node_id.is_none() || generated.is_some() {
                generated_text_fill(cv)
            } else {
                absolute_to_rgba8(&cv.get_inherited_text().color)
            },
            extract_text_shadows(cv),
            glyph_run_style(ctx.provider, cv),
        )
    };
    let resolved = match pseudo_style.as_deref() {
        Some(cv) => Some(run_style(cv)),
        None => doc.with_computed_style(element, run_style),
    };
    let Some((visible, color, shadows, glyph_style)) = resolved else {
        return Some(fallback(fallback_decorations(ctx.decoration)));
    };
    if !visible {
        return None;
    }
    let mut inline_opacity = 1.0_f32;
    let mut decorations = DecorationList::new();
    // An inline pseudo-element has no effect scope, so the run applies its opacity. Without a
    // line owner the origin's opacity is already an enclosing scope.
    let mut below_frag = generated.is_none() || node_id.is_some() || ctx.frag_node.is_some();
    let mut is_detached = generated.is_some_and(|text| text.is_marker && text.owns_fragment);
    if let Some(cv) = pseudo_style.as_deref() {
        if generated.is_some_and(|text| !text.owns_fragment) {
            inline_opacity = box_opacity(cv);
        }
        if let Some(run) = text_decoration_run(cv, *font_size_px) {
            decorations.push(run);
        }
        is_detached |= is_decoration_boundary(cv, doc, element);
    }
    let mut cur = (!is_detached).then_some(element);
    let root = doc.root();
    while let Some(id) = cur {
        if id == root {
            break;
        }
        if Some(id) == ctx.frag_node {
            below_frag = false;
        }
        let step = doc.with_computed_style(id, |cv| {
            let opacity = if below_frag { box_opacity(cv) } else { 1.0 };
            let boundary = is_decoration_boundary(cv, doc, id);
            below_frag &= !is_item_container(cv);
            (opacity, boundary, text_decoration_run(cv, *font_size_px))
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
        cur = flat_parent(doc, id);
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
        rtl_override,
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
    let Some(element) = node_id.and_then(|id| resolve_box_element(doc, id)) else {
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

struct TextClipBoxes {
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    border: PhysicalEdges,
    padding: PhysicalEdges,
}

impl TextClipBoxes {
    fn of_fragment(ctx: &LinePaintContext<'_>, view: LayoutView, fragment: Piece) -> Option<Self> {
        let Rounded(border_box) = view.border_box(fragment)?;
        let edges = view.edges(fragment)?;
        let (border, padding) = (edges.border, edges.padding);
        let border_rect = PhysicalRect {
            x: ctx.abs_origin.x,
            y: ctx.abs_origin.y,
            width: border_box.width,
            height: border_box.height,
        };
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
        Some(Self {
            border_rect,
            padding_rect,
            content_rect,
            border,
            padding,
        })
    }

    fn of_inline(target: PhysicalRect, cv: &ComputedValues) -> Self {
        Self {
            border_rect: target,
            padding_rect: target,
            content_rect: target,
            border: computed_border_widths(cv),
            padding: PhysicalEdges::default(),
        }
    }
}

fn text_clip_layers(
    ctx: &LinePaintContext<'_>,
    cv: &ComputedValues,
    element: NodeId,
    boxes: &TextClipBoxes,
) -> Option<TextClipBackground> {
    let radii = border_radii(cv, boxes.border_rect);
    let layers = extract_background_clip_text_layers(
        cv,
        Some(element),
        boxes.border_rect,
        boxes.padding_rect,
        boxes.content_rect,
        radii,
        boxes.border,
        boxes.padding,
        ctx.provider,
        Some(ctx.viewport_clip),
    );
    (!layers.is_empty()).then_some(TextClipBackground {
        bounds: boxes.border_rect,
        radii,
        layers,
    })
}

fn text_clip_background(
    ctx: &LinePaintContext<'_>,
    view: LayoutView,
    fragment: Piece,
    frag_node: Option<NodeId>,
    decorations: &FxHashMap<NodeId, PhysicalRect>,
    line: &LineBox,
    item: &LineItem,
    generated: Option<&GeneratedText>,
) -> Option<TextClipBackground> {
    let LineItem::TextRun {
        node_id,
        is_vertical,
        ..
    } = item
    else {
        return None;
    };
    let doc = ctx.doc?;
    if let Some((text, cv)) = generated.and_then(|text| Some((text, text.style.as_deref()?))) {
        if has_background_clip_text(cv) {
            let boxes = if text.owns_fragment {
                TextClipBoxes::of_fragment(ctx, view, fragment)?
            } else {
                let run = text_run_rect(ctx, line, item);
                let mut target = line_bounds(ctx, line).unwrap_or(run);
                if !*is_vertical {
                    (target.x, target.width) = (run.x, run.width);
                }
                TextClipBoxes::of_inline(target, cv)
            };
            let own = text_clip_layers(ctx, cv, text.origin, &boxes);
            if own.is_some() {
                return own;
            }
        }
    }
    let element = resolve_box_element(doc, node_id.or(ctx.frag_node)?)?;
    doc.with_computed_style(element, |cv| {
        if !has_background_clip_text(cv) {
            return None;
        }
        let boxes = if ctx.frag_node == Some(element) && frag_node == Some(element) {
            TextClipBoxes::of_fragment(ctx, view, fragment)?
        } else {
            let target = decorations
                .get(&element)
                .copied()
                .or_else(|| line_bounds(ctx, line))
                .unwrap_or_else(|| text_run_rect(ctx, line, item));
            TextClipBoxes::of_inline(target, cv)
        };
        text_clip_layers(ctx, cv, element, &boxes)
    })
    .flatten()
}

/// Round half away from zero without the libm roundf call; wasm has floor and copysign.
#[inline]
fn round_half_away(v: f32) -> f32 {
    let (abs, whole) = (v.abs(), v.abs().floor());
    let step = if abs - whole >= 0.5 { 1.0 } else { 0.0 };
    (whole + step).copysign(v)
}

fn element_has_text_clip(
    doc: &Document,
    element: NodeId,
    cache: &mut FxHashMap<NodeId, bool>,
) -> bool {
    if let Some(&found) = cache.get(&element) {
        return found;
    }
    let found = doc
        .with_computed_style(element, has_background_clip_text)
        .unwrap_or(false);
    cache.insert(element, found);
    found
}

fn text_clip_may_apply(
    ctx: &LinePaintContext<'_>,
    item: &LineItem,
    generated: Option<&GeneratedText>,
    cache: &mut FxHashMap<NodeId, bool>,
) -> bool {
    let Some(doc) = ctx.doc else {
        return false;
    };
    if generated
        .and_then(|text| text.style.as_deref())
        .is_some_and(has_background_clip_text)
    {
        return true;
    }
    let LineItem::TextRun { node_id, .. } = item else {
        return false;
    };
    let Some(owner) = node_id.or(ctx.frag_node) else {
        return false;
    };
    let Some(element) = resolve_box_element(doc, owner) else {
        return false;
    };
    element_has_text_clip(doc, element, cache)
}

#[allow(clippy::too_many_arguments)]
fn paint_text_run<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    fragment: Piece,
    frag_node: Option<NodeId>,
    decorations: &FxHashMap<NodeId, PhysicalRect>,
    line: &LineBox,
    item: &LineItem,
    ctx: &LinePaintContext<'_>,
    style: &ResolvedTextRunStyle,
    generated: Option<&GeneratedText>,
    text: Option<&SourceText<'_>>,
    glyph_scratch: &mut Vec<PaintGlyph>,
    clip_text_cache: &mut FxHashMap<NodeId, bool>,
) {
    let LineItem::TextRun {
        node_id,
        font_id,
        font_size_px,
        glyph_start,
        glyph_len,
        source_end,
        x,
        y,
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
    let source = view.glyphs().get(start..end).unwrap_or(&[]);
    let vert = *is_vertical;
    let (bx, by) = if vert {
        (
            snap_to_pixel(
                ctx.abs_origin.x + vertical_baseline_x(ctx, line, *font_id, *font_size_px),
            ),
            ctx.abs_origin.y + *y,
        )
    } else {
        (
            ctx.abs_origin.x + *x,
            snap_to_pixel(ctx.abs_origin.y + line.rect.y + line.baseline),
        )
    };
    let se = *source_end;
    let rtl = *is_rtl || style.rtl_override;
    let ascending = source
        .windows(2)
        .all(|pair| pair[0].cluster <= pair[1].cluster);
    let reverse_source = rtl && ascending && source.len() > 1;
    let selected = text.and_then(|text| text.selected_span(view, item));
    let count = source.len();
    // A long horizontal run skips blocks whose box cannot reach the sink's frame; the margin
    // covers ink past the advance, shadows and blur.
    let cull = !vert && count > 64 && !sink.omits_lines_outside() && !sink.wants_text_run_hint();
    let size = positive_or(*font_size_px, 16.0);
    let (mut rx, mut ry) = (2.0 * size, 2.0 * size);
    for shadow in &style.shadows {
        let blur = 1.5 * shadow.blur.max(0.0);
        rx = rx.max(2.0 * size + shadow.dx.abs() + blur);
        ry = ry.max(2.0 * size + shadow.dy.abs() + blur);
    }
    glyph_scratch.clear();
    glyph_scratch.reserve(if cull { 64 } else { count });
    let mut pen = 0.0;
    // Glyphs of one cluster all draw the same letters. These end where the next cluster in reading
    // order starts, which is the one before it in a right-to-left run.
    let mut prev: Option<(u32, u32)> = None;
    // Glyphs sit at quarters of a pixel, so rounding in layout does not change how they look.
    let snap = |x: f32| round_half_away(x * 4.0) / 4.0;
    let glyph_at = |i: usize| {
        let at = if reverse_source { count - 1 - i } else { i };
        &source[at]
    };
    for block_start in (0..count).step_by(64) {
        let block_end = (block_start + 64).min(count);
        if cull {
            let (mut p, mut x0, mut x1) = (pen, f32::INFINITY, f32::NEG_INFINITY);
            let (mut y0, mut y1, mut finite) = (f32::INFINITY, f32::NEG_INFINITY, true);
            for i in block_start..block_end {
                let glyph = glyph_at(i);
                let (gx, gy) = (bx + p + glyph.x_offset, by + glyph.y_offset);
                let end_x = gx + glyph.advance;
                finite = finite && gx.is_finite() && gy.is_finite() && end_x.is_finite();
                (x0, x1) = (x0.min(gx.min(end_x)), x1.max(gx.max(end_x)));
                (y0, y1) = (y0.min(gy), y1.max(gy));
                p += glyph.advance;
            }
            let (w, h) = ((x1 - x0) + 2.0 * rx, (y1 - y0) + 2.0 * ry);
            let bounds = rect(x0 - rx, y0 - ry, w, h);
            if finite && sink.bounds_outside(bounds) {
                pen = p;
                // A skipped block's last cluster ends as a right-to-left run's chain ends it.
                if rtl {
                    let cluster = glyph_at(block_end - 1).cluster;
                    let first = (0..block_end - 1)
                        .rev()
                        .find(|&i| glyph_at(i).cluster != cluster)
                        .map_or(0, |i| i + 1);
                    let before = first.checked_sub(1).map(|i| glyph_at(i).cluster);
                    let end = before.filter(|&next| next > cluster).unwrap_or(se);
                    prev = Some((cluster, end.max(cluster)));
                }
                continue;
            }
        }
        for i in block_start..block_end {
            let glyph = glyph_at(i);
            let cluster = glyph.cluster;
            let next = if rtl {
                prev.map(|(start, end)| if start == cluster { end } else { start })
            } else {
                let mut clusters = source[i..].iter().map(|g| g.cluster);
                clusters.find(|&next| next != cluster)
            };
            let end = next.filter(|&next| next > cluster).unwrap_or(se);
            let end = end.max(cluster);
            // The transform of a vertical run puts its origin on the baseline.
            let (ox, oy) = if vert { (pen, 0.0) } else { (bx + pen, by) };
            glyph_scratch.push(PaintGlyph {
                glyph_id: glyph.glyph_id,
                x: snap(ox + glyph.x_offset),
                y: oy + glyph.y_offset,
                source_start: cluster,
                source_end: end,
            });
            pen += glyph.advance;
            prev = Some((cluster, end));
        }
    }
    paint_text_run_selection(
        sink,
        bx,
        by,
        if vert {
            ctx.abs_origin.x + line.rect.x
        } else {
            ctx.abs_origin.y + line.rect.y
        },
        positive_or(
            if vert {
                line.rect.width
            } else {
                line.rect.height
            },
            positive_or(*font_size_px, 16.0),
        ),
        vert,
        &selected.unwrap_or_default(),
        text.map_or(Rgba8::TRANSPARENT, SourceText::background)
            .with_opacity(style.opacity),
    );
    sink.set_glyph_run_style(Some(style.glyph_style));
    let wants_hint = sink.wants_text_run_hint();
    let text_hint = text.filter(|_| wants_hint).and_then(SourceText::text);
    let bg = text_clip_may_apply(ctx, item, generated, clip_text_cache)
        .then(|| {
            text_clip_background(
                ctx,
                view,
                fragment,
                frag_node,
                decorations,
                line,
                item,
                generated,
            )
        })
        .flatten();
    if let Some(bg) = bg {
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
    if !style.shadows.is_empty() {
        let mut shadow_glyphs: Vec<PaintGlyph> = Vec::with_capacity(glyph_scratch.len());
        let shadow_count = style.shadows.len().min(crate::DEFAULT_MAX_LAYERS as usize);
        for shadow in style.shadows[..shadow_count].iter().rev() {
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
    }
    if let Some(node) = node_id {
        sink.begin_part(*node, PaintPartKind::Text);
    }
    let glyphs = glyph_scratch.as_slice();
    let parts = match text {
        Some(text) => text.parts(glyphs),
        None => split_selected(glyphs, &(0..0)).map(|(part, _)| (part, None)),
    };
    for (glyphs, selected_color) in parts.into_iter().filter(|(part, _)| !part.is_empty()) {
        if let Some(text) = text_hint {
            sink.begin_text_run_hint(text);
        }
        let color = selected_color.unwrap_or(style.color);
        sink.draw_glyph_run(PaintGlyphRun {
            font_id: *font_id,
            font_size_px: *font_size_px,
            color: color.with_opacity(style.opacity),
            baseline_y: by,
            is_vertical: vert,
            glyphs,
        });
        if text_hint.is_some() {
            sink.end_text_run_hint();
        }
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
        FormControlPaintSpec::Select {
            label,
            text_color,
            font_size,
            draw_box,
            appearance_none,
        } => {
            if *draw_box {
                paint_control_box(sink, control, SELECT_BORDER_COLOR);
            }
            let inset = if *appearance_none {
                0.0
            } else {
                SELECT_LABEL_INSET
            };
            let arrow_space = if *appearance_none {
                0.0
            } else {
                SELECT_ARROW_SPACE
            };
            if !*appearance_none {
                paint_select_arrow(sink, control, *text_color);
            }
            let size = positive_or(*font_size, 0.0).min(control.height.max(0.0));
            let width = control.width - inset - arrow_space;
            if !label.is_empty() && size > 0.0 && width > 0.0 {
                let middle = control.y + control.height * 0.5;
                let y = sink
                    .form_text_baseline_shift(label, size)
                    .map_or(middle - size * 0.62, |shift| {
                        (middle + shift).round() - size
                    });
                let text_rect = rect(control.x + inset, y, width, size);
                sink.push_clip(ClipShape::Rect(control));
                sink.draw_form_control_text(text_rect, label, *text_color);
                sink.pop_clip();
            }
        }
    }
    if node.is_some() {
        sink.end_part();
    }
}

const SELECT_BORDER_COLOR: Rgba8 = Rgba8::new(118, 118, 118, 255);
/// Space before the label of a dropdown, and space after it that its arrow takes.
const SELECT_LABEL_INSET: f32 = 5.0;
const SELECT_ARROW_SPACE: f32 = 17.0;

/// UA default placeholder colour used when no ::placeholder rule matches.
pub const PLACEHOLDER_COLOR: Rgba8 = Rgba8::new(117, 117, 117, 255);

#[allow(clippy::too_many_arguments)]
fn paint_text_run_selection<S: PaintSink>(
    sink: &mut S,
    bx: f32,
    by: f32,
    line_start: f32,
    line_height: f32,
    vert: bool,
    selected: &Range<f32>,
    color: Rgba8,
) {
    let (start, length) = (selected.start, selected.end - selected.start);
    if length <= 0.0 || color.is_transparent() {
        return;
    }
    let highlight = if vert {
        rect(line_start, by + start, line_height, length)
    } else {
        rect(bx + start, line_start, length, line_height)
    };
    sink.fill_rect(highlight.pixel_snapped(), color);
}

/// The chevron that marks a dropdown.
fn paint_select_arrow<S: PaintSink>(sink: &mut S, control: PhysicalRect, color: Rgba8) {
    let center_x = f64::from(control.x + control.width - 9.5);
    let center_y = f64::from(control.y + control.height * 0.5);
    if control.width < SELECT_ARROW_SPACE || control.height < 6.0 {
        return;
    }
    let (half_width, half_height, thickness) = (4.0, 2.0, 1.8);
    let mut path = kurbo::BezPath::new();
    path.move_to((center_x - half_width, center_y - half_height));
    path.line_to((center_x, center_y + half_height));
    path.line_to((center_x + half_width, center_y - half_height));
    path.line_to((center_x + half_width, center_y - half_height + thickness));
    path.line_to((center_x, center_y + half_height + thickness));
    path.line_to((center_x - half_width, center_y - half_height + thickness));
    path.close_path();
    sink.fill_path(&path, color);
}

pub(crate) fn paint_control_box<S: PaintSink>(sink: &mut S, control: PhysicalRect, accent: Rgba8) {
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
    use super::{BackgroundLayer, FormControlPaintSpec, InlinePieceTotals, LinePaintContext, TextDecorationFlags, TextDecorationSpec, MAX_GRADIENT_TILE_STOPS, MAX_TILES_PER_AXIS, MAX_TOTAL_TILES};
    use crate::selected_text::SelectedTexts;
    use crate::borders_shadows::CornerRadius;
    use crate::ksc0_sink::{Ksc0Sink, HEADER_SIZE};
    use crate::{BlendModeKind, ClipShape, FilterOp, GradientSpace, GradientStop, PaintGlyph, PaintGlyphRun, PaintPartKind, PaintSink, Rgba8};
    use style::selector_parser::PseudoElement;
    use wave_dom::{Document, NodeId};
    use wave_layout::box_tree::PseudoSource;
    use wave_layout::fragment::{FragmentInit, FragmentPayload, FragmentTree, LineBox, LineItem};
    use wave_layout::view::{LayoutView, Piece};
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
        repeat_images: bool, repeats: Vec<(PhysicalRect, PhysicalRect, u64)>,
        frame: Option<PhysicalRect>,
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
        fn bounds_outside(&self, bounds: PhysicalRect) -> bool {
            let Some(f) = self.frame else { return false };
            bounds.x + bounds.width < f.x || bounds.x > f.x + f.width
                || bounds.y + bounds.height < f.y || bounds.y > f.y + f.height
        }
        fn draw_image_ref(&mut self, r: PhysicalRect, h: u64) { self.images.push((r, h)); }
        fn fill_image_repeat(&mut self, area: PhysicalRect, tile: PhysicalRect, h: u64) -> bool {
            if self.repeat_images { self.repeats.push((area, tile, h)); }
            self.repeat_images
        }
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
    fn fragment(tree: &mut FragmentTree, payload: FragmentPayload) -> Piece {
        let box_id = BoxId::from_index(0).expect("box id");
        let id = tree.alloc_fragment(FragmentInit::new(box_id, None, PhysicalRect::default()));
        tree.get_mut(id).expect("fragment").set_payload(payload);
        LayoutView::for_paint(tree).piece(id)
    }
    fn glyph(id: u32, cluster: u32) -> ShapedGlyph { ShapedGlyph { glyph_id: id, cluster, ..Default::default() } }
    fn line(tree: &mut FragmentTree, baseline: f32, items: &[LineItem]) -> LineBox {
        let (item_start, item_len) = tree.push_line_items(items);
        LineBox { baseline, item_start, item_len, ..Default::default() }
    }
    fn text_run(n: u32, gs: u32, gl: u32, se: u32, vert: bool) -> LineItem {
        LineItem::TextRun { node_id: Some(node(n)), generated_by: None, font_id: 4, font_size_px: 16.0, glyph_start: gs, glyph_len: gl,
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
    fn capped_tiled_image_fills_its_whole_area_in_one_repeat_draw() {
        let tiled = |size: f32, position: PhysicalPoint, repeat_y: bool, work| BackgroundLayer::TiledImage {
            image_hash: 5, tile_size: PhysicalSize { width: size, height: size }, tile_position: position,
            repeat_x: true, repeat_y, clip: None, work,
        };
        let paint = |border: PhysicalRect, viewport: PhysicalRect, layer: BackgroundLayer| {
            let mut sink = RecordingSink { repeat_images: true, ..RecordingSink::default() };
            paint_backgrounds(&mut sink, Some(node(0)), border, [CornerRadius::ZERO; 4], viewport, &[layer]);
            sink
        };
        let origin = PhysicalPoint { x: 0.0, y: 0.0 };
        let canvas = rect(0.0, 0.0, 800.0, 600.0);
        let page = rect(0.0, 0.0, 800.0, 5000.0);
        let full = paint(page, canvas, tiled(1.0, origin, true, None));
        assert!(full.images.is_empty(), "a capped layer still drew {} tiles", full.images.len());
        assert_eq!(full.repeats, [(canvas, rect(0.0, 0.0, 1.0, 1.0), 5)]);
        let row = paint(page, canvas, tiled(1.0, PhysicalPoint { x: 0.5, y: 40.0 }, false, None));
        assert_eq!(row.repeats, [(rect(0.0, 40.0, 800.0, 1.0), rect(0.5, 40.0, 1.0, 1.0), 5)]);
        let uncapped = paint(page, canvas, tiled(10.0, origin, true, None));
        assert!(uncapped.repeats.is_empty());
        assert_eq!(uncapped.images.len(), 80 * 60);
        let metered = paint(page, canvas, tiled(1.0, origin, true, Some(1)));
        assert!(metered.repeats.is_empty(), "a metered SVG layer skipped its work budget");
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
    fn round_half_away_matches_f32_round() {
        let values = [-0.0f32, -0.5, 0.49999997, 8388609.0, -8388609.0, f32::INFINITY,
            f32::NEG_INFINITY, f32::NAN, 0.5, -1.5, 2.5, 0.25, -0.25, 1.0e30, -1.0e-30];
        for v in values {
            let (got, want) = (super::round_half_away(v), v.round());
            assert!(
                got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()),
                "round_half_away({v}) = {got}, f32::round = {want}"
            );
        }
    }

    #[test]
    fn culled_long_run_keeps_the_glyphs_of_the_uncut_run() {
        let shaped: Vec<ShapedGlyph> = (0..5000u32).map(|i| ShapedGlyph {
            x_advance: 8.0, x_offset: (i % 3) as f32 * 0.5, y_offset: -0.5,
            ..glyph(1000 + i % 700, i / 2)
        }).collect();
        let frame = rect(0.0, 0.0, 300.0, 120.0);
        let paint_run = |scroll: f32, rtl: bool, frame: Option<PhysicalRect>| -> Vec<PaintGlyph> {
            let mut tree = FragmentTree::new();
            let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
            let item = LineItem::TextRun { node_id: Some(node(1)), generated_by: None, font_id: 4,
                font_size_px: 16.0, glyph_start, glyph_len, source_start: 0, source_end: 3000,
                x: 0.0, y: 0.0, width: 40_000.0, is_rtl: rtl, is_vertical: false };
            let line_box = line(&mut tree, 12.0, std::slice::from_ref(&item));
            let (start, len) = tree.push_lines([line_box]);
            let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
            let view = LayoutView::for_paint(&tree);
            let ctx = LinePaintContext {
                doc: None, frag_node: None, abs_origin: PhysicalPoint { x: -scroll, y: 0.0 },
                text_color: Rgba8::new(0, 0, 0, 255), opacity: 1.0, decoration: None,
                viewport_clip: frame.unwrap_or(rect(-1.0e7, -1.0e7, 2.0e7, 2.0e7)),
                provider: None, fragment_hidden: false,
                inline_piece_totals: InlinePieceTotals::default(), selection: None,
            };
            let style = super::ResolvedTextRunStyle {
                color: Rgba8::new(0, 0, 0, 255), opacity: 1.0, decorations: super::DecorationList::new(),
                shadows: Vec::new(), glyph_style: crate::GlyphRunStyle::default(), rtl_override: false,
            };
            let mut sink = RecordingSink { frame, ..Default::default() };
            let mut scratch = Vec::new();
            let decorations: rustc_hash::FxHashMap<NodeId, PhysicalRect> = Default::default();
            super::paint_text_run(&mut sink, view, frag, None, &decorations, &line_box, &item, &ctx,
                &style, None, None, &mut scratch, &mut Default::default());
            sink.glyph_runs.remove(0).3
        };
        let fields = |g: &PaintGlyph| (g.glyph_id, g.x.to_bits(), g.y.to_bits(), g.source_start, g.source_end);
        for rtl in [false, true] {
            for scroll in [0.0, 20_000.0, 39_000.0] {
                let all = paint_run(scroll, rtl, None);
                assert_eq!(all.len(), 5000);
                let cut = paint_run(scroll, rtl, Some(frame));
                assert!(cut.len() < all.len(), "rtl {rtl} scroll {scroll} kept every glyph");
                let at = all.iter().position(|g| fields(g) == fields(&cut[0]))
                    .expect("the first kept glyph is in the uncut run");
                for (i, g) in cut.iter().enumerate() {
                    assert_eq!(fields(g), fields(&all[at + i]), "rtl {rtl} scroll {scroll} glyph {i}");
                }
                for g in all.iter().filter(|g| g.x >= 0.0 && g.x <= 300.0) {
                    assert!(cut.iter().any(|c| fields(c) == fields(g)),
                        "rtl {rtl} scroll {scroll} lost the glyph at {}", g.x);
                }
            }
        }
    }

    #[test]
    fn run_extent_keeps_the_float_minimum_rules() {
        use wave_layout::fragment::FragmentGlyph;
        let glyph = |advance: f32, x_offset: f32, y_offset: f32| FragmentGlyph {
            glyph_id: 1, cluster: 0, advance, x_offset, y_offset,
        };
        // What f32::min and f32::max gave: a NaN operand is ignored, an infinite bound is not.
        let reference = |glyphs: &[FragmentGlyph]| -> Option<(f32, f32, f32, f32, f32)> {
            let (mut total, mut min_x, mut max_x) = (0.0_f32, f32::INFINITY, f32::NEG_INFINITY);
            let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
            for glyph in glyphs {
                if !glyph.advance.is_finite() || glyph.advance < 0.0 { return None; }
                total += glyph.advance;
                min_x = min_x.min(glyph.x_offset);
                max_x = max_x.max(glyph.x_offset);
                min_y = min_y.min(glyph.y_offset);
                max_y = max_y.max(glyph.y_offset);
            }
            if !total.is_finite() || !min_x.is_finite() || !min_y.is_finite() { return None; }
            Some((total, min_x, max_x, min_y, max_y))
        };
        let cases: Vec<Vec<FragmentGlyph>> = vec![
            vec![glyph(2.0, 0.0, 0.0), glyph(3.0, -1.5, 2.5)],
            vec![glyph(2.0, f32::NAN, 0.0), glyph(3.0, 1.0, f32::NAN)],
            vec![glyph(2.0, f32::NAN, f32::NAN)],
            vec![glyph(2.0, f32::INFINITY, 0.0)],
            vec![glyph(2.0, 0.0, f32::NEG_INFINITY)],
            vec![glyph(f32::NAN, 0.0, 0.0)],
            vec![glyph(-1.0, 0.0, 0.0)],
            vec![glyph(f32::INFINITY, 0.0, 0.0)],
            vec![glyph(f32::MAX, 0.0, 0.0), glyph(f32::MAX, 0.0, 0.0)],
            vec![],
        ];
        for (i, glyphs) in cases.iter().enumerate() {
            assert_eq!(super::run_extent(glyphs), reference(glyphs), "case {i}");
        }
        let mixed = [glyph(2.0, f32::NAN, 0.0), glyph(3.0, 1.0, f32::NAN)];
        assert_eq!(super::run_extent(&mixed), Some((5.0, 1.0, 1.0, 0.0, 0.0)));
    }

    #[test]
    fn paint_line_boxes_emits_glyphs_decorations_and_vertical_transform() {
        let mut tree = FragmentTree::new();
        let first = ShapedGlyph { x_advance: 8.0, x_offset: 0.5, y_offset: -0.5, ..glyph(5, 0) };
        let second = ShapedGlyph { x_advance: 7.0, ..glyph(6, 1) };
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&[first, second], false);
        let vertical = ShapedGlyph { y_advance: 10.0, x_offset: -3.0, y_offset: 8.0, ..glyph(9, 0) };
        let (vertical_start, vertical_len) = tree.push_shaped_glyphs(&[vertical], true);
        let lines = [
            line(&mut tree, 12.0, &[
                LineItem::InlineBoxDecoration {
                    node_id: Some(node(2)), generated_by: None, rect: rect(2.0, 3.0, 10.0, 4.0),
                    margin_offset_x: 1.5, opacity: 0.5,
                    cut_start: false, cut_end: false, before: 0.0,
                },
                text_run(3, glyph_start, glyph_len, 2, false),
            ]),
            LineBox {
                rect: rect(5.0, 0.0, 16.0, 60.0),
                ..line(&mut tree, 12.0, &[text_run(1, vertical_start, vertical_len, 4, true)])
            },
        ];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let spec = TextDecorationSpec { flags: TextDecorationFlags::UNDERLINE | TextDecorationFlags::LINE_THROUGH,
            color: Rgba8::new(255, 0, 0, 255), thickness: 2.0 };
        let mut sink = RecordingSink::default();
        let mut glyph_scratch = Vec::new();
        paint_line_boxes(
            &mut sink,
            view,
            frag,
            PhysicalPoint { x: 100.0, y: 200.0 },
            Rgba8::new(10, 20, 30, 255),
            0.5,
            Some(spec),
            &mut glyph_scratch,
            None,
        );
        assert_eq!(sink.parts, [PaintPartKind::Text, PaintPartKind::TextDecoration, PaintPartKind::Text, PaintPartKind::TextDecoration]);
        assert_eq!(sink.opacities, [0.25]);
        assert_rect_close(sink.fills[0].0, rect(104.0, 203.0, 10.0, 4.0));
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
        assert_eq!(sink.transforms, [[0.0, 1.0, -1.0, 0.0, 109.0, 200.0]]);
        assert!(sink.glyph_runs[1].2);
        let glyph = &sink.glyph_runs[1].3[0];
        assert_close(glyph.x, -3.0);
        assert_close(glyph.y, 8.0);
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
        let text_color = Rgba8::new(9, 8, 7, 255);
        let select_spec = |draw_box| FormControlPaintSpec::Select { label: "Choice".to_owned(), text_color, font_size: 12.0, draw_box, appearance_none: false };
        let select = paint_control(2, rect(0.0, 0.0, 120.0, 21.0), &select_spec(true));
        assert_eq!(select.parts, [PaintPartKind::FormControl]);
        assert_eq!(select.fills[0].0, rect(0.0, 0.0, 120.0, 21.0));
        assert_eq!(select.form_texts.len(), 1); assert_eq!(select.form_texts[0].1, "Choice");
        assert_rect_close(select.form_texts[0].0, rect(5.0, 3.06, 98.0, 12.0)); assert_eq!(select.form_texts[0].2, text_color);
        let author_box = paint_control(2, rect(0.0, 0.0, 120.0, 21.0), &select_spec(false));
        assert!(!author_box.fills.iter().any(|(fill, _)| fill.width == 120.0));
        assert_eq!(author_box.form_texts.len(), 1);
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
            node_id: Some(span), generated_by: None, rect: rect(0.0, 0.0, 10.0, 10.0), margin_offset_x: 0.0, opacity: 1.0,
            cut_start: false, cut_end: false, before: 0.0,
        }])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: None, abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::new(255, 0, 0, 255), opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 100.0, 100.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
        assert!(sink.fills.is_empty());
    }

    struct PseudoProvider(PseudoSource, BoxId);
    impl crate::PaintResourceProvider for PseudoProvider {
        fn generating_pseudo(&self, box_id: BoxId) -> Option<PseudoSource> { (box_id == self.1).then_some(self.0) }
    }

    #[test]
    fn generated_text_inherits_the_line_owners_glyph_style() {
        let (doc, heading) = styled_doc(
            "<!doctype html><h3 style='font-weight:700;font-style:italic;text-decoration:underline;\
             color:red;-webkit-text-fill-color:rgb(0,128,0)'>Title</h3>", "h3",
        );
        let mut run = text_run(0, 0, 1, 1, false);
        if let LineItem::TextRun { node_id, .. } = &mut run { *node_id = None; }
        let mut ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(heading), abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let style = super::resolve_text_run_style(&ctx, None, &run).expect("visible generated text");
        assert_close(style.glyph_style.weight, 700.0);
        assert!(style.glyph_style.italic);
        ctx.fragment_hidden = true;
        assert!(super::resolve_text_run_style(&ctx, None, &run).is_none());
        ctx.fragment_hidden = false;
        let own_box = BoxId::from_index(0).expect("box id");
        let provider = PseudoProvider(PseudoSource { origin: heading, pseudo: PseudoElement::Marker, parent: None }, own_box);
        ctx.provider = Some(&provider);
        ctx.frag_node = None;
        let mut last = None;
        let marker = super::generated_text_for(&ctx, Some(own_box), &run, &mut last);
        let style = super::resolve_text_run_style(&ctx, marker, &run).expect("visible marker");
        assert_close(style.glyph_style.weight, 700.0);
        assert_eq!(style.color, Rgba8::new(0, 128, 0, 255));
        assert!(style.decorations.is_empty());
    }

    fn generated_style(css: &str, pseudo: PseudoElement, in_line_of_owner: bool) -> Option<super::ResolvedTextRunStyle> {
        let html = format!("<!doctype html><style>p{{color:blue;font-weight:400;text-decoration:underline}}{css}</style><p>x</p>");
        let (doc, owner) = styled_doc(&html, "p");
        let mut run = text_run(0, 0, 1, 1, false);
        let own_box = BoxId::from_index(u32::from(in_line_of_owner)).expect("box id");
        if let LineItem::TextRun { node_id, generated_by, .. } = &mut run {
            *node_id = None;
            *generated_by = Some(own_box);
        }
        let provider = PseudoProvider(PseudoSource { origin: owner, pseudo, parent: None }, own_box);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: in_line_of_owner.then_some(owner), abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: Some(&provider), fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut last = None;
        let generated = super::generated_text_for(&ctx, Some(own_box), &run, &mut last);
        super::resolve_text_run_style(&ctx, generated, &run)
    }

    #[test]
    fn generated_text_paints_with_its_pseudo_elements_style() {
        let css = "p::before{content:'x';color:red;font:italic 700 16px serif;opacity:.5;\
            text-decoration:line-through;text-shadow:1px 2px 0 lime} p::after{content:'x';\
            -webkit-text-fill-color:lime}";
        let before = generated_style(css, PseudoElement::Before, true).expect("visible");
        assert_eq!(before.color, Rgba8::new(255, 0, 0, 255));
        assert_close(before.glyph_style.weight, 700.0);
        assert!(before.glyph_style.italic);
        assert_close(before.opacity, 0.5);
        let block = generated_style(css, PseudoElement::Before, false).expect("visible");
        assert_close(block.opacity, 1.0);
        assert_eq!(before.shadows.iter().map(|s| s.color).collect::<Vec<_>>(), [Rgba8::new(0, 255, 0, 255)]);
        let lines: Vec<_> = before.decorations.iter().map(|run| (run.spec.flags, run.spec.color)).collect();
        assert_eq!(lines, [
            (TextDecorationFlags::LINE_THROUGH, Rgba8::new(255, 0, 0, 255)),
            (TextDecorationFlags::UNDERLINE, Rgba8::new(0, 0, 255, 255)),
        ]);
        let after = generated_style(css, PseudoElement::After, true).expect("visible");
        assert_eq!(after.color, Rgba8::new(0, 255, 0, 255));
        assert_close(after.glyph_style.weight, 400.0);
        assert!(after.shadows.is_empty());
    }

    #[test]
    fn generated_text_visibility_and_decoration_reach_follow_the_pseudo() {
        let hidden = "p{visibility:hidden} p::before{content:'x';visibility:visible}";
        assert!(generated_style(hidden, PseudoElement::Before, true).is_some());
        assert!(generated_style("p::before{content:'x';visibility:hidden}", PseudoElement::Before, true).is_none());
        let floated = "p::before{content:'x';float:left}";
        let style = generated_style(floated, PseudoElement::Before, false).expect("visible");
        assert!(style.decorations.is_empty(), "a float stops its element's underline");
        let marker = "p{display:list-item} p::marker{color:lime}";
        let outside = generated_style(marker, PseudoElement::Marker, false).expect("visible");
        assert_eq!(outside.color, Rgba8::new(0, 255, 0, 255));
        assert!(outside.decorations.is_empty());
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
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(div), abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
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
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(inner), abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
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
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            doc: Some(&doc_boundary), frag_node: Some(abs_inner), abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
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
            node_id: Some(span), generated_by: None, rect: rect(0.0, 0.0, 20.0, 20.0), margin_offset_x: 0.0, opacity: 1.0,
            cut_start: false, cut_end: false, before: 0.0,
        }])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: None, abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 100.0, 100.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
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
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: None, abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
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
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(div), abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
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

    #[test]
    fn dom_text_selection_paints_highlight_rect_before_glyphs() {
        let (mut doc, p) = styled_doc("<!doctype html><html><body><p id='p'>hello world</p></body></html>", "#p");
        let text_node = doc.children(p).into_iter().next().expect("text node");
        assert!(doc.set_dom_selection(text_node, 2, text_node, 5));
        let mut tree = FragmentTree::new();
        let shaped = [
            ShapedGlyph { x_advance: 10.0, ..glyph(1, 0) },
            ShapedGlyph { x_advance: 10.0, ..glyph(2, 1) },
            ShapedGlyph { x_advance: 10.0, ..glyph(3, 2) },
            ShapedGlyph { x_advance: 10.0, ..glyph(4, 3) },
            ShapedGlyph { x_advance: 10.0, ..glyph(5, 4) },
            ShapedGlyph { x_advance: 10.0, ..glyph(6, 5) },
        ];
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
        let mut run = text_run(0, glyph_start, glyph_len, 11, false);
        if let LineItem::TextRun { node_id, .. } = &mut run { *node_id = Some(text_node); }
        let lines = [line(&mut tree, 16.0, &[run])];
        let (start, len) = tree.push_lines(lines);
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let selection = SelectedTexts::of(&doc);
        let ctx = LinePaintContext {
            doc: Some(&doc), frag_node: Some(p), abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
            text_color: Rgba8::BLACK, opacity: 1.0, decoration: None,
            viewport_clip: rect(0.0, 0.0, 200.0, 200.0), provider: None, fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: selection.as_ref(),
        };
        let mut sink = RecordingSink::default();
        let mut budget = 128usize;
        paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut budget, &mut Vec::new(), None);
        let color = crate::selected_text::Highlight::DEFAULT.background;
        let highlight = sink.fills.iter().find(|(_, c)| *c == color).expect("highlight rect");
        assert_rect_close(highlight.0, rect(35.0, 20.0, 30.0, 16.0));
        assert!(sink.events.iter().position(|e| *e == "fill").unwrap() < sink.events.iter().position(|e| *e == "glyph").unwrap());
    }
}
