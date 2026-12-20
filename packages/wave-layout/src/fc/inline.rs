// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline formatting, intrinsic sizing, line breaking, and glyph placement.
#[rustfmt::skip]
mod inner {
use wave_dom::flat_tree::for_each_flat_child;
use wave_dom::NodeKind;
use wave_text::bidi_segment::{
    collapse_whitespace_into_ascii_flag, line_break_opportunities_configured, next_tab_stop,
    reset_trailing_line_ws_levels, resolve_bidi_runs_known_ascii, visual_reorder_levels_into,
    BidiRun, BreakOpportunity, LineBreakConfig,
};
use wave_text::fonts::FontId;
use wave_text::shape::{ShapedBuffer, ShapedGlyph, ShapedRun, ShapeRunOptions, ShapeRunParams};
use crate::box_tree::{is_inline_level_box, BoxKind, BoxTree, StyleId};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition};
use crate::fc::block::solve_auto_margins;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, FragmentPayload, LineBox, LineItem};
use crate::geometry::{Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxSizing, BoxStyle, FloatSide, LengthPctAuto, OverflowWrap, PositionKind, TextAlign, VerticalAlign};
use crate::{BoxId, FragmentId};
const FIT_SLACK: f32 = 1e-3;
type NodeId = wave_dom::NodeId;

const FONT_CACHE_SLOTS: usize = 256;
const FONT_CACHE_NONE: u32 = u32::MAX - 1;
const FONT_SLOT_EMPTY: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct AsciiFontSlot { key: u64, font: u32 }

/// Fixed zero-allocation cache of per-style ASCII font resolutions.
struct AsciiFontCache {
    generation: u32,
    len: usize,
    slots: [AsciiFontSlot; FONT_CACHE_SLOTS],
}

impl Default for AsciiFontCache {
    fn default() -> Self {
        Self {
            generation: u32::MAX,
            len: usize::MAX,
            slots: [AsciiFontSlot { key: FONT_SLOT_EMPTY, font: FONT_CACHE_NONE }; FONT_CACHE_SLOTS],
        }
    }
}

impl AsciiFontCache {
    #[inline]
    fn sync(&mut self, fonts: &wave_text::fonts::FontRegistry) {
        let gen = fonts.generation();
        let len = fonts.len();
        if self.generation != gen || self.len != len {
            self.generation = gen;
            self.len = len;
            self.slots.fill(AsciiFontSlot { key: FONT_SLOT_EMPTY, font: FONT_CACHE_NONE });
        }
    }

    #[inline]
    fn resolve(&mut self, fonts: &wave_text::fonts::FontRegistry, style_id: StyleId, style: &BoxStyle, ch: Option<char>) -> Option<FontId> {
        if fonts.is_empty() {
            return None;
        }
        if let Some(c) = ch {
            if (c as u32) < 128 {
                let byte = c as u8;
                let key = (u64::from(style_id.0) << 8) | u64::from(byte);
                let index = ((style_id.0.wrapping_mul(2654435761) ^ u32::from(byte)) as usize) & (FONT_CACHE_SLOTS - 1);
                let slot = self.slots[index];
                if slot.key == key {
                    return if slot.font == FONT_CACHE_NONE { None } else { FontId::from_index(slot.font) };
                }
                let font = self.resolve_direct(fonts, style, Some(c));
                self.slots[index] = AsciiFontSlot { key, font: font.map_or(FONT_CACHE_NONE, FontId::index) };
                return font;
            }
        }
        self.resolve_direct(fonts, style, ch)
    }

    fn resolve_direct(&self, fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle, ch: Option<char>) -> Option<FontId> {
        let families: smallvec::SmallVec<[&str; 8]> = style.font_families.iter().map(String::as_str).collect();
        fonts.resolve_detailed(&families, style.generic_family, style.font_weight, style.font_style, style.font_stretch, ch).map(|resolved| resolved.id)
    }
}

/// Reusable scratch buffers shared across inline formatting contexts in one layout pass.
#[derive(Default)]
pub struct InlineScratch {
    ascii_font_cache: AsciiFontCache,
    collapsed_buf: String,
    raw: Vec<Raw>,
    visit_stack: Vec<Visit>,
    dom_stack: Vec<DomVisit>,
    dom_child_buf: Vec<NodeId>,
    child_buf: Vec<BoxId>,
    keep_buf: Vec<bool>,
    prune_stack: Vec<(usize, bool)>,
    items: Vec<Item>,
    parts_pool: Vec<Part>,
    shaped: ShapedBuffer,
    bidi: Vec<BidiRun>,
    breaks: Vec<BreakOpportunity>,
    plans: Vec<Plan>,
    lines: Vec<LineBox>,
    children: Vec<FragmentId>,
    oofs: Vec<(BoxId, OofStaticPosition, bool)>,
    visuals: Vec<VisualItem>,
    extras: Vec<f32>,
    levels: Vec<u8>,
    order: Vec<usize>,
    line_items: Vec<LineItem>,
    glyph_tmp: Vec<ShapedGlyph>,
    line_ranges: Vec<(usize, usize)>,
    seen_nodes: Vec<NodeId>,
    active_spans: Vec<(Option<NodeId>, f32, f32)>,
}

impl InlineScratch {
    fn clear_for_pass(&mut self) {
        self.collapsed_buf.clear();
        self.raw.clear();
        self.visit_stack.clear();
        self.dom_stack.clear();
        self.dom_child_buf.clear();
        self.child_buf.clear();
        self.keep_buf.clear();
        self.prune_stack.clear();
        self.items.clear();
        self.parts_pool.clear();
        self.shaped.clear();
        self.bidi.clear();
        self.breaks.clear();
        self.plans.clear();
        self.lines.clear();
        self.children.clear();
        self.oofs.clear();
        self.visuals.clear();
        self.extras.clear();
        self.levels.clear();
        self.order.clear();
        self.line_items.clear();
        self.glyph_tmp.clear();
        self.line_ranges.clear();
        self.seen_nodes.clear();
        self.active_spans.clear();
    }
}

#[derive(Clone, Copy)]
struct Edge {
    node_id: Option<NodeId>,
    width: f32,
    margin: f32,
    opacity: f32,
    level: u8,
    break_after: bool,
    start: bool,
    offset_x: f32,
    offset_y: f32,
}
#[derive(Clone, Copy)]
struct RawText { node_id: Option<NodeId>, start: u32, len: u32, style_id: StyleId, is_ascii: bool, offset_x: f32, offset_y: f32 }
#[derive(Clone, Copy)]
enum Raw { Text(RawText), Edge(Edge, bool), Atomic(BoxId), Oof(BoxId, bool), Break }
#[derive(Clone, Copy)]
enum Visit { Enter(BoxId, f32, f32), Exit(Edge) }
#[derive(Clone, Copy)]
enum DomVisit { Enter(NodeId, StyleId, f32, f32), Exit(Edge) }
#[derive(Clone, Copy)]
struct Tab { space: f32, size: f32, length: bool }
#[derive(Clone, Copy)]
struct Part {
    run: ShapedRun,
    node_id: Option<NodeId>,
    level: u8,
    tab: Option<Tab>,
    trailing_start: u16,
    trailing_len: u16,
    trailing_width: f32,
    line_height: f32,
    ascent: f32,
    descent: f32,
    valign: VerticalAlign,
    offset_x: f32,
    offset_y: f32,
    soft_hyphen: bool,
    text_base: u32,
}
#[derive(Clone, Copy)]
struct TextAtom { part_start: u32, part_len: u16, trailing_width: f32, visible: bool, break_after: bool, mandatory: bool, conditional_hyphen: bool }
#[derive(Clone, Copy)]
struct Atomic { fragment: Option<FragmentId>, size: PhysicalSize, padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, inline: f32, block: f32, margin_start: f32, margin_end: f32, margin_before: f32, margin_after: f32, baseline: f32, level: u8, valign: VerticalAlign, font_size: f32, offset_x: f32, offset_y: f32 }
#[derive(Clone, Copy)]
enum Item { Text(TextAtom), Edge(Edge), Pending(BoxId), Atomic(Atomic), Oof(BoxId, bool) }

impl Part {
    #[inline]
    fn width(&self, x: f32) -> f32 {
        self.tab.as_ref().map_or(self.run.advance, |tab| (next_tab_stop(x, tab.space, tab.size, tab.length) - x).max(0.0))
    }
}
impl TextAtom {
    #[inline]
    fn parts<'a>(&self, pool: &'a [Part]) -> &'a [Part] {
        let s = self.part_start as usize;
        &pool[s..s + self.part_len as usize]
    }
    #[inline]
    fn width(&self, x: f32, pool: &[Part]) -> f32 {
        let mut cursor = x;
        for part in self.parts(pool) { cursor += part.width(cursor); }
        cursor - x
    }
}
impl Item {
    #[inline]
    fn width(&self, x: f32, pool: &[Part]) -> f32 {
        match self {
            Self::Text(text) => text.width(x, pool),
            Self::Edge(edge) => edge.width,
            Self::Atomic(atomic) => atomic.inline + atomic.margin_start + atomic.margin_end,
            Self::Pending(_) | Self::Oof(_, _) => 0.0,
        }
    }
    #[inline]
    fn trailing(&self) -> f32 { if let Self::Text(text) = self { text.trailing_width } else { 0.0 } }
    #[inline]
    fn visible(&self) -> bool {
        match self { Self::Text(text) => text.visible, Self::Edge(edge) => edge.width != 0.0, Self::Atomic(_) | Self::Pending(_) => true, Self::Oof(_, _) => false }
    }
    #[inline]
    fn break_after(&self, wrap: bool) -> bool {
        match self { Self::Text(text) => text.break_after, Self::Edge(edge) => edge.break_after, Self::Atomic(_) | Self::Pending(_) | Self::Oof(_, _) => wrap }
    }
    #[inline]
    fn mandatory(&self) -> bool { matches!(self, Self::Text(TextAtom { mandatory: true, .. })) }
}
#[derive(Clone, Copy)]
struct Edges { padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, logical: LogicalEdges, border_logical: LogicalEdges, margin_logical: LogicalEdges }
#[derive(Clone, Copy)]
struct Plan { start: usize, end: usize, block: f32, band: (f32, f32), indent: f32, used: f32, trailing: f32, visible: bool, wrapped: bool, mandatory: bool, truncated: bool }
#[derive(Clone, Copy)]
enum Visual { Text(usize, usize), Edge(usize), Atomic(usize) }
#[derive(Clone, Copy)]
struct VisualItem { level: u8, width: f32, extra: f32, trim_trailing: bool, item: Visual }
struct ShapeInput<'a> {
    source: &'a str,
    node_id: Option<NodeId>,
    style: &'a BoxStyle,
    style_id: StyleId,
    level: u8,
    trim: usize,
    fonts: &'a wave_text::fonts::FontRegistry,
    font_cache: &'a mut AsciiFontCache,
    font_generation: u32,
    is_vertical: bool,
    shaper: &'a mut wave_text::shape::Shaper,
    out: &'a mut ShapedBuffer,
    parts_pool: &'a mut Vec<Part>,
    trailing: &'a mut f32,
    advance_only: bool,
    text_base: u32,
    offset_x: f32,
    offset_y: f32,
}
struct PlanInput<'a> {
    items: &'a [Item],
    parts_pool: &'a [Part],
    space: &'a ConstraintSpace,
    exclusions: &'a ExclusionSpace,
    inline: f32,
    block_origin: f32,
    exclusion_inline_origin: f32,
    exclusion_container_inline: f32,
    indent: f32,
    height: f32,
    wrap: bool,
}
struct LineRenderInput<'a> {
    plan: Plan,
    style: &'a BoxStyle,
    edges: Edges,
    container: PhysicalSize,
    height: f32,
    quirks: bool,
    retain_lines: bool,
}

/// Measure an inline formatting context's min-content and max-content sizes.
pub fn measure_inline(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(style) = boxes.style(box_id) else { return IntrinsicSizes::default() };
    let (mode, indent, allow_wrap) = (style.writing_mode, style.text_indent.resolve_or_zero(space.pct_inline), style.white_space.allows_wrap());
    let mut s = ctx.inline_scratch.take().unwrap_or_else(|| Box::new(InlineScratch::default()));
    s.clear_for_pass();
    collect(ctx, box_id, space, &mut s);
    shape_items(ctx, &mut s, true, None);
    for idx in 0..s.items.len() {
        let Item::Pending(id) = s.items[idx] else { continue };
        s.items[idx] = Item::Atomic(atomic_dimensions(ctx, id, space, mode));
    }
    let result = measure_items(&s.items, &s.parts_pool, indent, allow_wrap);
    ctx.inline_scratch = Some(s);
    result
}
/// Lay out an inline formatting context into line fragments.
pub fn layout_inline(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, exclusions: &mut ExclusionSpace) -> FragmentId {
    let boxes = ctx.boxes;
    let Some(root) = boxes.get(box_id) else { return ctx.layout_child(box_id, space, exclusions) };
    let (style, node_id) = (boxes.style_by_id(root.style_id), root.node_id);
    let mode = style.writing_mode;
    let direction = style.direction;
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let available = space.fixed_inline.unwrap_or(space.available.inline).max(0.0);
    let raw_edges = edges(style, basis, mode, direction);
    let (pb_inline, pb_block) = extents(raw_edges.logical);
    let (inline, margin_a, margin_b) = if let Some(used) = space.used_inline {
        let m = style.margin.map(|v| v.resolve(Some(basis)));
        if mode.is_vertical() { (used.max(0.0), m[0].unwrap_or(0.0), m[2].unwrap_or(0.0)) } else { (used.max(0.0), m[3].unwrap_or(0.0), m[1].unwrap_or(0.0)) }
    } else {
        root_inline_plan(style, available, basis, pb_inline)
    };
    let mut edges = raw_edges;
    if mode.is_vertical() {
        edges.margin.top = margin_a;
        edges.margin.bottom = margin_b;
    } else {
        edges.margin.left = margin_a;
        edges.margin.right = margin_b;
    }
    recompute_logical(&mut edges, mode, direction);
    let border_inline = inline + pb_inline;
    let mut s = ctx.inline_scratch.take().unwrap_or_else(|| Box::new(InlineScratch::default()));
    s.clear_for_pass();
    collect(ctx, box_id, space, &mut s);
    let definitely_below_band = space.abs_block_y > space.keep_inline_band.1;
    shape_items(ctx, &mut s, definitely_below_band, Some(inline));
    for idx in 0..s.items.len() {
        let Item::Pending(id) = s.items[idx] else { continue };
        let mut atom = atomic_dimensions(ctx, id, space, mode);
        let (child_height_auto, is_replaced) = ctx.boxes.get(id).map_or((true, false), |node| {
            let st = ctx.boxes.style_by_id(node.style_id);
            (st.height.is_auto(), node.kind == BoxKind::Replaced)
        });
        let child_edges = phys_extent(atom.padding, atom.border, mode, direction);
        let pb_inline_child = child_edges.inline_start + child_edges.inline_end;
        let pb_block_child = child_edges.block_start + child_edges.block_end;
        let content_inline_child = (atom.inline - pb_inline_child).max(0.0);
        let content_block_child = (atom.block - pb_block_child).max(0.0);
        let mut child_space = space.clone();
        child_space.fixed_inline = Some(atom.inline);
        child_space.fixed_block = Some(atom.block);
        child_space.available = LogicalSize { inline: atom.inline, block: atom.block };
        child_space.used_inline = Some(content_inline_child);
        child_space.used_block = if is_replaced || !child_height_auto { Some(content_block_child) } else { None };
        if is_replaced || !child_height_auto { child_space.pct_block = Some(content_block_child); }
        let fragment = ctx.layout_child(id, &child_space, exclusions);
        atom.fragment = Some(fragment);
        if let Some(child) = ctx.fragments.get(fragment) {
            let laid = PhysicalSize { width: child.border_rect.width, height: child.border_rect.height };
            if laid.width > 0.0 || laid.height > 0.0 {
                atom.size = laid;
                let logical = laid.to_logical(mode);
                atom.inline = logical.inline;
                atom.block = logical.block;
            }
            atom.baseline = child.first_baseline().unwrap_or(atom.baseline);
        }
        ctx.fragments.set_padding(fragment, atom.padding);
        ctx.fragments.set_border(fragment, atom.border);
        ctx.fragments.set_margin(fragment, atom.margin);
        s.items[idx] = Item::Atomic(atom);
    }
    let has_atomic_or_oof = s
        .items
        .iter()
        .any(|item| matches!(item, Item::Atomic(_) | Item::Oof(_, _)));
    let indent = style.text_indent.resolve_or_zero(Some(inline));
    let line_height = line_height(style, &s.items, &s.parts_pool, &ctx.text.fonts);
    make_plans(
        PlanInput {
            items: &s.items,
            parts_pool: &s.parts_pool,
            space,
            exclusions,
            inline,
            block_origin: edges.logical.block_start,
            exclusion_inline_origin: space.bfc_inline_offset + edges.logical.inline_start,
            exclusion_container_inline: if space.bfc_container_inline > 0.0 { space.bfc_container_inline } else { inline },
            indent,
            height: line_height,
            wrap: style.white_space.allows_wrap(),
        },
        &mut s.plans,
    );
    clamp(&mut s.plans, style.line_clamp);
    let block_basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    let min_h = bound_inline_height(style.min_height, block_basis, pb_block, style.box_sizing).unwrap_or(0.0).max(0.0);
    let max_h = bound_inline_height(style.max_height, block_basis, pb_block, style.box_sizing).unwrap_or(f32::INFINITY).max(min_h);
    let auto_content = s.plans.iter().filter(|p| p.visible).map(|p| p.block + line_height).fold(0.0, f32::max).max(root_block_size(style, space, pb_block, mode));
    let content_block = space.used_block.map_or(auto_content.max(min_h).min(max_h).max(0.0), |used| used.max(0.0));
    let border_block = content_block + pb_block;
    let size = LogicalSize { inline: border_inline, block: border_block }.to_physical(mode);
    let container = PhysicalSize { width: size.width, height: size.height };
    let retain_lines = space.abs_block_y + border_block >= space.keep_inline_band.0
        && space.abs_block_y <= space.keep_inline_band.1;
    let mut scroll = container;
    let mut first_baseline = None;
    let mut last_baseline = None;
    let mut visible_line_count = 0u32;
    if !retain_lines && !has_atomic_or_oof {
        let (mut first_plan, mut last_plan) = (None, None);
        for plan in &s.plans {
            if !plan.visible {
                continue;
            }
            visible_line_count = visible_line_count.saturating_add(1);
            if first_plan.is_none() {
                first_plan = Some(*plan);
            }
            last_plan = Some(*plan);
        }
        if let Some(first) = first_plan {
            let first_value = plan_baseline(
                ctx,
                &s,
                style,
                edges,
                container,
                line_height,
                space.quirks_mode,
                first,
            );
            first_baseline = Some(first_value);
            let last = last_plan.expect("last visible plan exists with first");
            let same = last.start == first.start && last.end == first.end && last.block == first.block;
            last_baseline = Some(if same {
                first_value
            } else {
                plan_baseline(
                    ctx,
                    &s,
                    style,
                    edges,
                    container,
                    line_height,
                    space.quirks_mode,
                    last,
                )
            });
        }
    } else {
        let plan_count = s.plans.len();
        for pi in 0..plan_count {
            let plan = s.plans[pi];
            let line = render_line(
                ctx,
                &mut s,
                LineRenderInput {
                    plan,
                    style,
                    edges,
                    container,
                    height: line_height,
                    quirks: space.quirks_mode,
                    retain_lines,
                },
                &mut scroll,
            );
            if let Some(line) = line {
                let bl = line.rect.y + line.baseline;
                if first_baseline.is_none() {
                    first_baseline = Some(bl);
                }
                last_baseline = Some(bl);
                visible_line_count = visible_line_count.saturating_add(1);
                if retain_lines {
                    s.lines.push(line);
                }
            }
        }
    }
    let payload = if retain_lines {
        let (start, len) = ctx.fragments.push_lines(s.lines.iter().copied());
        FragmentPayload::LineRange { start, len }
    } else {
        FragmentPayload::EvictedInline { line_count: visible_line_count }
    };
    let rect = PhysicalRect { x: 0.0, y: 0.0, width: size.width, height: size.height };
    let stacking = ctx.creates_stacking_context(box_id);
    let fragment = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node_id, rect)
            .padding(edges.padding)
            .border(edges.border)
            .margin(edges.margin)
            .scroll_overflow(scroll)
            .baselines(first_baseline, last_baseline)
            .z_index(style.z_index)
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !oof(style))
            .clips_overflow(style.overflow_x != crate::style_extract::OverflowMode::Visible || style.overflow_y != crate::style_extract::OverflowMode::Visible)
            .payload(payload),
    );
    for &child in &s.children { ctx.fragments.append_child(fragment, child); }
    for node in s.seen_nodes.iter().copied() { ctx.fragments.register_inline_node(node, fragment); }
    let cb = ctx.fragments.get(fragment).map_or(rect, |f| { let b = f.border(ctx.fragments); let p = f.padding_rect(ctx.fragments); PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height } });
    for &(id, mut pos, fixed) in &s.oofs {
        pos.inline_cb_rect = Some(cb);
        ctx.oof_candidates.push(OofCandidate { box_id: id, static_pos: pos, is_fixed: fixed, inline_cb_owner: Some(box_id) });
    }
    if style.position == PositionKind::Sticky {
        let cb_frag = ctx.ancestor_fragment(box_id);
        let scroll_frag = ctx.scroll_container_fragment(box_id);
        crate::fc::replaced_oof::record_sticky_constraint_in(ctx, fragment, style, cb, cb_frag, scroll_frag);
    }
    ctx.inline_scratch = Some(s);
    fragment
}
fn collect(ctx: &LayoutCtx<'_>, root: BoxId, space: &ConstraintSpace, s: &mut InlineScratch) {
    if let (Some(root_box), Some(doc)) = (ctx.boxes.get(root), ctx.doc) {
        if root_box.is_inline_dom_direct() {
            if let Some(root_node) = root_box.node_id {
                let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
                let block_basis = space.pct_block.or(space.fixed_block);
                collect_direct_dom(ctx, doc, root_node, root_box.style_id, basis, block_basis, s);
                return;
            }
        }
    }
    if let Some(root_node) = ctx.boxes.get(root) {
        if root_node.kind == BoxKind::Text {
            let node_style = ctx.boxes.style_by_id(root_node.style_id);
            let (mut seen, mut prior_space) = (false, false);
            push_collapsed_text(s, ctx.box_text(root), root_node.node_id, root_node.style_id, node_style, &mut seen, &mut prior_space, 0.0, 0.0);
            prune(ctx.boxes, s);
            return;
        }
    }
    s.child_buf.clear();
    s.child_buf.extend(ctx.boxes.children(root));
    for &id in s.child_buf.iter().rev() { s.visit_stack.push(Visit::Enter(id, 0.0, 0.0)); }
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let block_basis = space.pct_block.or(space.fixed_block);
    let (mut seen, mut prior_space) = (false, false);
    while let Some(visit) = s.visit_stack.pop() {
        let (id, off_x, off_y) = match visit {
            Visit::Exit(edge) => { s.raw.push(Raw::Edge(edge, false)); continue; }
            Visit::Enter(id, x, y) => (id, x, y),
        };
        let Some(node) = ctx.boxes.get(id) else { continue };
        let node_style = ctx.boxes.style_by_id(node.style_id);
        if oof(node_style) { s.raw.push(Raw::Oof(id, node_style.position == PositionKind::Fixed)); continue; }
        match node.kind {
            BoxKind::Text => {
                push_collapsed_text(s, ctx.box_text(id), node.node_id, node.style_id, node_style, &mut seen, &mut prior_space, off_x, off_y);
            }
            BoxKind::Inline => {
                if is_br_node(ctx, node.node_id) {
                    s.raw.push(Raw::Break);
                    continue;
                }
                let (rx, ry) = relative_inline_offset(node_style, basis, block_basis);
                let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                {
                    let wrap = node_style.white_space.allows_wrap();
                    let start = inline_edge(node.node_id, node_style, basis, true, wrap, cur_x, cur_y);
                    let end = inline_edge(node.node_id, node_style, basis, false, wrap, cur_x, cur_y);
                    s.raw.push(Raw::Edge(start, true));
                    s.visit_stack.push(Visit::Exit(end));
                }
                s.child_buf.clear();
                s.child_buf.extend(ctx.boxes.children(id));
                for &cid in s.child_buf.iter().rev() { s.visit_stack.push(Visit::Enter(cid, cur_x, cur_y)); }
            }
            _ if is_inline_level_box(node.kind, node_style.display) => s.raw.push(Raw::Atomic(id)),
            _ => {}
        }
    }
    prune(ctx.boxes, s);
}

fn is_br_node(ctx: &LayoutCtx<'_>, node_id: Option<NodeId>) -> bool {
    let Some(node_id) = node_id else { return false; };
    ctx.doc.is_some_and(|doc| doc.element(node_id).is_some_and(|el| &*el.local_name == "br"))
}

fn relative_inline_offset(style: &BoxStyle, basis: f32, block_basis: Option<f32>) -> (f32, f32) {
    if style.position != PositionKind::Relative { return (0.0, 0.0); }
    let [top, right, bottom, left] = style.inset;
    let (left, right) = (left.resolve(Some(basis)), right.resolve(Some(basis)));
    let (top, bottom) = (top.resolve(block_basis), bottom.resolve(block_basis));
    let x = match style.direction { Direction::Ltr => left.or(right.map(|value| -value)), Direction::Rtl => right.map(|value| -value).or(left) }.unwrap_or(0.0);
    let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
    (x, y)
}

#[allow(clippy::too_many_arguments)]
fn push_collapsed_text(
    s: &mut InlineScratch,
    raw_text: &str,
    node_id: Option<NodeId>,
    style_id: StyleId,
    node_style: &BoxStyle,
    seen: &mut bool,
    prior_space: &mut bool,
    offset_x: f32,
    offset_y: f32,
) {
    let start = s.collapsed_buf.len();
    let (bidi_only, is_ascii) = collapse_whitespace_into_ascii_flag(
        raw_text,
        node_style.white_space,
        !*seen || *prior_space,
        &mut s.collapsed_buf,
    );
    let end = s.collapsed_buf.len();
    let len = end - start;
    *prior_space = node_style.white_space.collapses_spaces() && s.collapsed_buf[start..end].ends_with(' ');
    *seen |= len > 0;
    if len > 0 && !bidi_only {
        s.raw.push(Raw::Text(RawText {
            node_id,
            start: u32::try_from(start).unwrap_or(u32::MAX),
            len: u32::try_from(len).unwrap_or(u32::MAX),
            style_id,
            is_ascii,
            offset_x,
            offset_y,
        }));
    } else {
        s.collapsed_buf.truncate(start);
    }
}

fn collect_direct_dom(
    ctx: &LayoutCtx<'_>,
    doc: &wave_dom::Document,
    root_node: NodeId,
    root_style: StyleId,
    basis: f32,
    block_basis: Option<f32>,
    s: &mut InlineScratch,
) {
    push_dom_children_rev(doc, root_node, root_style, 0.0, 0.0, s);
    let (mut seen, mut prior_space) = (false, false);
    while let Some(visit) = s.dom_stack.pop() {
        let (nid, parent_style, off_x, off_y) = match visit {
            DomVisit::Exit(edge) => { s.raw.push(Raw::Edge(edge, false)); continue; }
            DomVisit::Enter(nid, st, x, y) => (nid, st, x, y),
        };
        let Some(links) = doc.links(nid) else { continue };
        match links.kind {
            NodeKind::Text => {
                if let Some(raw_text) = doc.text(nid) {
                    let st = ctx.boxes.style_by_id(parent_style);
                    push_collapsed_text(s, raw_text, Some(nid), parent_style, st, &mut seen, &mut prior_space, off_x, off_y);
                }
            }
            NodeKind::Element => {
                let Some(sid) = doc
                    .with_computed_style(nid, |cv| ctx.boxes.style_id_for_computed(cv as *const _ as usize))
                    .flatten()
                else {
                    continue;
                };
                let st = ctx.boxes.style_by_id(sid);
                if st.display == crate::style_extract::DisplayMode::None {
                    continue;
                }
                if doc.element(nid).is_some_and(|el| &*el.local_name == "br") {
                    s.raw.push(Raw::Break);
                    continue;
                }
                let (rx, ry) = relative_inline_offset(st, basis, block_basis);
                let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                {
                    let wrap = st.white_space.allows_wrap();
                    let start = inline_edge(Some(nid), st, basis, true, wrap, cur_x, cur_y);
                    let end = inline_edge(Some(nid), st, basis, false, wrap, cur_x, cur_y);
                    s.raw.push(Raw::Edge(start, true));
                    s.dom_stack.push(DomVisit::Exit(end));
                }
                push_dom_children_rev(doc, nid, sid, cur_x, cur_y, s);
            }
            NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
            NodeKind::Document | NodeKind::ShadowRoot => {}
        }
    }
    prune(ctx.boxes, s);
}

fn push_dom_children_rev(doc: &wave_dom::Document, parent: NodeId, style: StyleId, off_x: f32, off_y: f32, s: &mut InlineScratch) {
    s.dom_child_buf.clear();
    for_each_flat_child(doc, parent, |child| s.dom_child_buf.push(child));
    for &cid in s.dom_child_buf.iter().rev() {
        s.dom_stack.push(DomVisit::Enter(cid, style, off_x, off_y));
    }
}
fn prune(boxes: &BoxTree, s: &mut InlineScratch) {
    let has_edge = s.raw.iter().any(|r| matches!(r, Raw::Edge(_, _)));
    if !has_edge { return; }
    s.keep_buf.clear();
    s.keep_buf.resize(s.raw.len(), true);
    s.prune_stack.clear();
    for (i, item) in s.raw.iter().enumerate() {
        match item {
            Raw::Edge(_, true) => s.prune_stack.push((i, false)),
            Raw::Edge(_, false) => if let Some((start, has)) = s.prune_stack.pop() {
                let start_visible = match s.raw.get(start) { Some(Raw::Edge(edge, _)) => edge.width != 0.0 || edge.margin != 0.0, _ => false };
                let end_visible = match item { Raw::Edge(edge, _) => edge.width != 0.0 || edge.margin != 0.0, _ => false };
                if !has && !start_visible && !end_visible { s.keep_buf[start] = false; s.keep_buf[i] = false; }
                else if let Some(parent) = s.prune_stack.last_mut() { parent.1 = true; }
            },
            Raw::Text(t) => {
                let slice = &s.collapsed_buf[t.start as usize..(t.start + t.len) as usize];
                if content(slice, boxes.style_by_id(t.style_id).white_space) {
                    if let Some(parent) = s.prune_stack.last_mut() { parent.1 = true; }
                }
            }
            Raw::Atomic(_) => if let Some(parent) = s.prune_stack.last_mut() { parent.1 = true; },
            Raw::Break => if let Some(parent) = s.prune_stack.last_mut() { parent.1 = true; },
            _ => {}
        }
    }
    let mut write = 0;
    for read in 0..s.raw.len() {
        if s.keep_buf[read] {
            s.raw[write] = s.raw[read];
            write += 1;
        }
    }
    s.raw.truncate(write);
}
fn shape_items(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, advance_only: bool, available: Option<f32>) {
    let boxes = ctx.boxes;
    let fonts = &ctx.text.fonts;
    s.ascii_font_cache.sync(fonts);
    let shaper = &mut ctx.text.shaper;
    for ri in 0..s.raw.len() {
        match s.raw[ri] {
            Raw::Text(text) => {
                let style = boxes.style_by_id(text.style_id);
                shape_text(text, style, fonts, shaper, s, advance_only, available);
            }
            Raw::Edge(edge, _) => s.items.push(Item::Edge(edge)),
            Raw::Atomic(id) => s.items.push(Item::Pending(id)),
            Raw::Oof(id, fixed) => s.items.push(Item::Oof(id, fixed)),
            Raw::Break => {
                let part_start = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
                s.items.push(Item::Text(TextAtom {
                    part_start,
                    part_len: 0,
                    trailing_width: 0.0,
                    visible: false,
                    break_after: false,
                    mandatory: true,
                    conditional_hyphen: false,
                }));
            }
        }
    }
}
fn shape_text(
    text: RawText,
    style: &BoxStyle,
    fonts: &wave_text::fonts::FontRegistry,
    shaper: &mut wave_text::shape::Shaper,
    s: &mut InlineScratch,
    advance_only: bool,
    available: Option<f32>,
) {
    let source_start = text.start as usize;
    let source_end = source_start + text.len as usize;
    let font_generation = s.ascii_font_cache.generation;
    let is_vertical = style.writing_mode.is_vertical();
    let InlineScratch { collapsed_buf, bidi, breaks, parts_pool, shaped, ascii_font_cache, items, .. } = s;
    let source = &collapsed_buf[source_start..source_end];
    resolve_bidi_runs_known_ascii(source, style.direction == Direction::Rtl, text.is_ascii, bidi);
    let cfg = LineBreakConfig {
        word_break: style.word_break,
        overflow_wrap: style.overflow_wrap,
        line_break: style.line_break,
        white_space: style.white_space,
    };
    line_break_opportunities_configured(source, text.is_ascii, cfg, breaks);
    let final_mandatory = source.as_bytes().last().is_some_and(|&b| b == b'\n')
        || (!text.is_ascii && source.chars().next_back().is_some_and(mandatory_char));
    breaks.push(BreakOpportunity::new(
        u32::try_from(source.len()).unwrap_or(u32::MAX),
        final_mandatory,
    ));
    let mut start = 0usize;
    let mut bidi_idx = 0usize;
    let single_level = if bidi.len() == 1 { Some(bidi[0].level) } else { None };
    let base_level = if style.direction == Direction::Rtl { 1u8 } else { 0u8 };
    for br in breaks.iter().copied() {
        let end = usize::try_from(br.byte_offset).unwrap_or(source.len());
        if end < start || end > source.len() { continue; }
        let mut visible_end = end;
        if br.mandatory {
            visible_end = source[..end].char_indices().next_back().map_or(end, |(offset, _)| offset);
        }
        let soft_hyphen = br.soft_hyphen
            && visible_end >= 2
            && &source.as_bytes()[visible_end - 2..visible_end] == b"\xC2\xAD";
        if soft_hyphen {
            visible_end -= 2;
        }
        let trim = if style.white_space.collapses_spaces() {
            trim_end_ws_len(&source[..visible_end])
        } else {
            visible_end
        };
        let part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
        let shaped_glyphs_mark = shaped.glyphs.len();
        let shaped_runs_mark = shaped.runs.len();
        let mut trailing = 0.0;
        macro_rules! make_input {
            ($level:expr) => {
                ShapeInput {
                    source,
                    node_id: text.node_id,
                    style,
                    style_id: text.style_id,
                    level: $level,
                    trim,
                    fonts,
                    font_cache: &mut *ascii_font_cache,
                    font_generation,
                    is_vertical,
                    shaper: &mut *shaper,
                    out: &mut *shaped,
                    parts_pool: &mut *parts_pool,
                    trailing: &mut trailing,
                    advance_only,
                    text_base: text.start,
                    offset_x: text.offset_x,
                    offset_y: text.offset_y,
                }
            };
        }
        if let Some(level) = single_level {
            if start < visible_end {
                let mut input = make_input!(level);
                shape_range(&mut input, start, visible_end);
            }
        } else {
            while bidi_idx < bidi.len() && usize::try_from(bidi[bidi_idx].end).unwrap_or(source.len()) <= start {
                bidi_idx += 1;
            }
            let mut cur = bidi_idx;
            while cur < bidi.len() {
                let run = bidi[cur];
                let run_start = usize::try_from(run.start).unwrap_or(0);
                if run_start >= visible_end { break; }
                let a = run_start.max(start);
                let b = usize::try_from(run.end).unwrap_or(source.len()).min(visible_end);
                if a < b {
                    let mut input = make_input!(run.level);
                    shape_range(&mut input, a, b);
                }
                cur += 1;
            }
        }
        let segment_chars = source[start..visible_end].chars().count();
        let total_advance: f32 = parts_pool[part_start as usize..].iter().map(|part| part.run.advance).sum();
        if style.overflow_wrap == OverflowWrap::BreakWord
            && available.is_some_and(|avail| total_advance > avail)
            && segment_chars > 1
            && !source[start..visible_end].chars().all(char::is_whitespace)
        {
            parts_pool.truncate(part_start as usize);
            shaped.glyphs.truncate(shaped_glyphs_mark);
            shaped.runs.truncate(shaped_runs_mark);
            let level = single_level.unwrap_or(base_level);
            let mut char_start = start;
            for (rel, ch) in source[start..visible_end].char_indices() {
                let char_end = start + rel + ch.len_utf8();
                let piece_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
                let mut piece_trailing = 0.0;
                if char_start < char_end {
                    let mut input = make_input!(level);
                    input.trim = char_end;
                    input.trailing = &mut piece_trailing;
                    shape_range(&mut input, char_start, char_end);
                }
                let piece_len = u16::try_from(parts_pool.len() - piece_start as usize).unwrap_or(u16::MAX);
                let visible = content(&source[char_start..char_end], style.white_space);
                items.push(Item::Text(TextAtom {
                    part_start: piece_start,
                    part_len: piece_len,
                    trailing_width: piece_trailing,
                    visible,
                    break_after: style.white_space.allows_wrap() && !br.mandatory,
                    mandatory: false,
                    conditional_hyphen: false,
                }));
                char_start = char_end;
            }
            start = end;
            continue;
        }
        let part_len = u16::try_from(parts_pool.len() - part_start as usize).unwrap_or(u16::MAX);
        if visible_end > start || br.mandatory {
            let visible = if style.white_space.collapses_spaces() {
                trim > start
            } else {
                content(&source[start..visible_end], style.white_space)
            };
            items.push(Item::Text(TextAtom {
                part_start,
                part_len,
                trailing_width: trailing,
                visible,
                break_after: style.white_space.allows_wrap() && !br.mandatory,
                mandatory: br.mandatory,
                conditional_hyphen: false,
            }));
        }
        if soft_hyphen {
            let hyphen_part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            let level = single_level.unwrap_or(base_level);
            if let Some(font) = ascii_font_cache.resolve(fonts, text.style_id, style, Some('-')) {
                let (bytes, face) = fonts.font_data(font).unwrap_or((&[], 0));
                let params = ShapeRunParams {
                    font_id: FontId::index(font),
                    font_generation,
                    font_bytes: bytes,
                    face_index: face,
                    font_size_px: style.font_size,
                    text: "-",
                    source_offset: u32::try_from(visible_end).unwrap_or(0),
                    is_rtl: level & 1 == 1,
                    is_vertical,
                    letter_spacing: style.letter_spacing,
                    word_spacing: style.word_spacing,
                    options: shape_options(style),
                };
                let run = shaper.shape_hyphen(params, shaped);
                let (ascent, descent, line_height) = part_metrics(fonts, Some(font), style);
                parts_pool.push(Part {
                    run,
                    node_id: text.node_id,
                    level,
                    tab: None,
                    trailing_start: u16::MAX,
                    trailing_len: 0,
                    trailing_width: 0.0,
                    line_height,
                    ascent,
                    descent,
                    valign: style.vertical_align,
                    offset_x: text.offset_x,
                    offset_y: text.offset_y,
                    soft_hyphen: true,
                    text_base: text.start,
                });
                let hyphen_len = u16::try_from(parts_pool.len() - hyphen_part_start as usize).unwrap_or(u16::MAX);
                items.push(Item::Text(TextAtom {
                    part_start: hyphen_part_start,
                    part_len: hyphen_len,
                    trailing_width: 0.0,
                    visible: false,
                    break_after: style.white_space.allows_wrap() && !br.mandatory,
                    mandatory: false,
                    conditional_hyphen: true,
                }));
            }
        }
        start = end;
    }
}
#[inline]
fn shape_options(style: &BoxStyle) -> ShapeRunOptions {
    ShapeRunOptions {
        weight: style.font_weight,
        optical_size: true,
        kerning: style.font_kerning,
        ligatures: style.font_ligatures,
    }
}
fn part_metrics(
    fonts: &wave_text::fonts::FontRegistry,
    font: Option<FontId>,
    style: &BoxStyle,
) -> (f32, f32, f32) {
    let metrics = font
        .and_then(|id| fonts.metrics(id, style.font_size))
        .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(style.font_size));
    let font_height = metrics.ascent + metrics.descent;
    let normal = metrics.line_height_normal();
    let line_height = style.line_height.unwrap_or(normal);
    let lead = ((line_height - font_height).max(0.0)) * 0.5;
    (metrics.ascent + lead, metrics.descent + lead, line_height.max(font_height))
}
#[inline]
fn trim_end_ws_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 {
        let byte = bytes[end - 1];
        if byte >= 0x80 {
            return s[..end].trim_end_matches(char::is_whitespace).len();
        }
        if !byte.is_ascii_whitespace() {
            return end;
        }
        end -= 1;
    }
    0
}
fn shape_range(input: &mut ShapeInput<'_>, start: usize, end: usize) {
    if input.style.white_space.collapses_spaces() {
        shape_piece(input, start, end, None);
        return;
    }
    let mut cursor = start;
    while cursor < end {
        let Some(rest) = input.source.get(cursor..end) else { break };
        if let Some(tab) = rest.find('\t') {
            let stop = cursor + tab;
            if stop > cursor {
                shape_piece(input, cursor, stop, None);
            }
            let count = input.parts_pool.len();
            shape_piece(
                input,
                stop,
                stop + 1,
                Some(Tab {
                    space: 0.0,
                    size: input.style.tab_size,
                    length: input.style.tab_size_is_length,
                }),
            );
            if input.parts_pool.len() > count {
                set_tab_space(input.parts_pool, count);
            }
            cursor = stop + 1;
        } else {
            shape_piece(input, cursor, end, None);
            break;
        }
    }
}
fn set_tab_space(parts: &mut [Part], index: usize) { if let Some(part) = parts.get_mut(index) { if let Some(tab) = part.tab.as_mut() { tab.space = part.run.advance; } } }
#[inline]
fn shape_piece(input: &mut ShapeInput<'_>, start: usize, end: usize, tab: Option<Tab>) {
    let style = input.style;
    let level = input.level;
    let value = if tab.is_some() { " " } else { &input.source[start..end] };
    let Some(offset) = u32::try_from(start).ok() else { return };
    let ch = value.chars().next();
    let font = input.font_cache.resolve(input.fonts, input.style_id, style, ch);
    let (font_id, bytes, face) = if input.fonts.is_empty() {
        (0, &[][..], 0)
    } else {
        let fid = font.map_or(0, FontId::index);
        let (b, f) = font.and_then(|id| input.fonts.font_data(id)).unwrap_or((&[], 0));
        (fid, b, f)
    };
    let params = ShapeRunParams {
        font_id,
        font_generation: input.font_generation,
        font_bytes: bytes,
        face_index: face,
        font_size_px: style.font_size,
        text: value,
        source_offset: offset,
        is_rtl: level & 1 == 1,
        is_vertical: input.is_vertical,
        letter_spacing: style.letter_spacing,
        word_spacing: style.word_spacing,
        options: shape_options(style),
    };
    let (ascent, descent, line_height) = part_metrics(input.fonts, font, style);
    if input.advance_only {
        let trim_local = if tab.is_none() && input.trim < end {
            input.trim.saturating_sub(start)
        } else {
            value.len()
        };
        let known_single_word =
            value.is_ascii() && tab.is_none() && style.white_space.collapses_spaces();
        let (advance, trailing_width) =
            input.shaper.measure_run_advance_split(params, trim_local, known_single_word, input.out);
        *input.trailing += trailing_width;
        let run = ShapedRun {
            font_id,
            font_size_px: style.font_size,
            glyph_start: 0,
            glyph_len: 0,
            source_start: u32::try_from(start).unwrap_or(u32::MAX),
            source_end: u32::try_from(end).unwrap_or(u32::MAX),
            advance,
            is_rtl: level & 1 == 1,
            is_vertical: input.is_vertical,
        };
        input.parts_pool.push(Part {
            run,
            node_id: input.node_id,
            level,
            tab,
            trailing_start: u16::MAX,
            trailing_len: 0,
            trailing_width,
            line_height,
            ascent,
            descent,
            valign: style.vertical_align,
            offset_x: input.offset_x,
            offset_y: input.offset_y,
            soft_hyphen: false,
            text_base: input.text_base,
        });
        return;
    }
    let run_index = input.out.runs.len();
    let glyph_start = input.out.glyphs.len();
    input.shaper.shape_run(params, input.out);
    let Some(mut run) = input.out.runs.get(run_index).copied() else { return };
    let mut trailing_start = u16::MAX;
    let mut trailing_len = 0u16;
    let mut trailing_width = 0.0;
    if tab.is_none() && input.trim < end {
        for i in glyph_start..input.out.glyphs.len() {
            let glyph = &input.out.glyphs[i];
            let cluster = usize::try_from(glyph.cluster).unwrap_or(usize::MAX);
            if cluster >= input.trim && cluster < end {
                let rel = u16::try_from(i - glyph_start).unwrap_or(u16::MAX);
                if trailing_start == u16::MAX {
                    trailing_start = rel;
                }
                trailing_len = trailing_len.saturating_add(1);
                let advance = if input.is_vertical { glyph.y_advance } else { glyph.x_advance };
                *input.trailing += advance;
                trailing_width += advance;
            }
        }
    }
    run.source_start = u32::try_from(start).unwrap_or(u32::MAX);
    run.source_end = u32::try_from(end).unwrap_or(u32::MAX);
    if let Some(record) = input.out.runs.get_mut(run_index) { *record = run; }
    input.parts_pool.push(Part {
        run,
        node_id: input.node_id,
        level,
        tab,
        trailing_start,
        trailing_len,
        trailing_width,
        line_height,
        ascent,
        descent,
        valign: style.vertical_align,
        offset_x: input.offset_x,
        offset_y: input.offset_y,
        soft_hyphen: false,
        text_base: input.text_base,
    });
}
fn atomic_dimensions(ctx: &mut LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace, parent_mode: WritingMode) -> Atomic {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(id) else { return Atomic { fragment: None, size: PhysicalSize::default(), padding: PhysicalEdges::default(), border: PhysicalEdges::default(), margin: PhysicalEdges::default(), inline: 0.0, block: 0.0, margin_start: 0.0, margin_end: 0.0, margin_before: 0.0, margin_after: 0.0, baseline: 0.0, level: 0, valign: VerticalAlign::Baseline, font_size: 16.0, offset_x: 0.0, offset_y: 0.0 } };
    let (style, meta, kind) = (boxes.style_by_id(node.style_id), *boxes.meta_of(node), node.kind);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let block_basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let margin_logical = margin.to_logical(parent_mode, style.direction);
    let size = if kind == BoxKind::Replaced {
        crate::fc::replaced_oof::resolve_replaced_size(style, &meta, space)
    } else {
        let intrinsic = ctx.measure_intrinsic(id, space);
        let mode = style.writing_mode;
        let logical = phys_extent(padding, border, mode, style.direction);
        let (pi, pb) = (logical.inline_start + logical.inline_end, logical.block_start + logical.block_end);
        let available = (basis - margin_logical.inline_start - margin_logical.inline_end - pi).max(0.0);
        let shrink = intrinsic.min_content.max(intrinsic.max_content.min(available)).max(0.0);
        let inline = axis_size(if mode.is_vertical() { style.height } else { style.width }, if mode.is_vertical() { style.min_height } else { style.min_width }, if mode.is_vertical() { style.max_height } else { style.max_width }, Some(basis), pi, style.box_sizing, shrink);
        let block = axis_size(if mode.is_vertical() { style.width } else { style.height }, if mode.is_vertical() { style.min_width } else { style.min_height }, if mode.is_vertical() { style.max_width } else { style.max_height }, block_basis, pb, style.box_sizing, 0.0);
        LogicalSize { inline: inline + pi, block: block + pb }.to_physical(mode)
    };
    let logical = size.to_logical(parent_mode);
    let (rx, ry) = relative_inline_offset(style, basis, block_basis);
    let (ox, oy) = if parent_mode.is_vertical() { (ry, rx) } else { (rx, ry) };
    let baseline = logical.block;
    Atomic { fragment: None, size, padding, border, margin, inline: logical.inline, block: logical.block, margin_start: margin_logical.inline_start, margin_end: margin_logical.inline_end, margin_before: margin_logical.block_start, margin_after: margin_logical.block_end, baseline, level: u8::from(style.direction == Direction::Rtl), valign: style.vertical_align, font_size: style.font_size, offset_x: ox, offset_y: oy }
}
fn measure_items(items: &[Item], pool: &[Part], indent: f32, wrap: bool) -> IntrinsicSizes {
    let (mut min, mut max, mut segment, mut line, mut trailing) =
        (0.0f32, 0.0f32, 0.0f32, indent, 0.0f32);
    let mut first = true;
    for item in items {
        let width = item.width(line, pool);
        line += width;
        segment += width;
        trailing = item.trailing();
        if item.break_after(wrap) || item.mandatory() {
            min = min.max((segment + (if first { indent } else { 0.0 }) - trailing).max(0.0));
            segment = 0.0;
            if item.mandatory() {
                max = max.max((line - trailing).max(0.0));
                line = 0.0;
                trailing = 0.0;
            }
            first = false;
        }
    }
    min = min.max((segment + (if first { indent } else { 0.0 }) - trailing).max(0.0));
    IntrinsicSizes {
        min_content: min,
        max_content: max.max((line - trailing).max(0.0)).max(min),
    }
}
fn local_band(bfc: (f32, f32), origin: f32, inline: f32) -> (f32, f32) {
    let start = (bfc.0 - origin).clamp(0.0, inline);
    let end = (bfc.1 - origin).clamp(start, inline);
    (start, end)
}
#[allow(clippy::too_many_arguments)]
fn first_item_retry(exclusions: &ExclusionSpace, at: f32, width: f32, band_width: f32, inline: f32, first_indent: f32, step: f32, container_bfc: f32) -> Option<f32> {
    let over_band = width > band_width - first_indent + FIT_SLACK;
    if !over_band || band_width >= inline - first_indent - FIT_SLACK { return None; }
    let (next, _, _) = exclusions.find_band_for_box(at, width.max(FIT_SLACK), step, container_bfc);
    (next > at + FIT_SLACK).then_some(next - at)
}
fn make_plans(input: PlanInput<'_>, plans: &mut Vec<Plan>) {
    let PlanInput { items, parts_pool, space, exclusions, inline, block_origin, exclusion_inline_origin, exclusion_container_inline, indent, height, wrap } = input;
    plans.clear();
    let container_bfc = exclusion_container_inline.max(inline);
    let (mut index, mut block, mut count) = (0usize, 0.0f32, 0usize);
    while index < items.len() {
        let step = height.max(FIT_SLACK);
        let at = space.fragmentainer_offset + block_origin + block;
        let band = local_band(exclusions.available_band(at, step, container_bfc), exclusion_inline_origin, inline);
        if band.1 - band.0 <= FIT_SLACK {
            let (next, _, _) = exclusions.find_band_for_box(at, FIT_SLACK, step, container_bfc);
            if next > at + FIT_SLACK { block += next - at; continue; }
        }
        let (start, mut used, mut tail) = (index, 0.0f32, 0.0f32);
        let (mut shown, mut wrapped, mut forced) = (false, false, false);
        let first_indent = if count == 0 { indent } else { 0.0 };
        let mut retry_advance = None;
        while index < items.len() {
            let item = &items[index];
            let width = item.width(first_indent + used, parts_pool);
            let band_width = band.1 - band.0;
            if index == start && !shown {
                if let Some(delta) = first_item_retry(exclusions, at, width, band_width, inline, first_indent, step, container_bfc) {
                    retry_advance = Some(delta);
                    break;
                }
            }
            let over = used - tail + width > band_width - first_indent + FIT_SLACK;
            if shown && index > start && items[index - 1].break_after(wrap) && over { wrapped = true; break; }
            used += width;
            tail = item.trailing();
            shown |= item.visible();
            index += 1;
            if item.mandatory() { forced = true; break; }
        }
        if let Some(delta) = retry_advance {
            block += delta.max(FIT_SLACK);
            continue;
        }
        let visible = shown || forced;
        plans.push(Plan { start, end: index, block, band, indent: first_indent, used, trailing: tail, visible, wrapped, mandatory: forced, truncated: false });
        if visible { count += 1; block += step; }
    }
    if plans.last().is_some_and(|plan| plan.mandatory) {
        let step = height.max(FIT_SLACK);
        let at = space.fragmentainer_offset + block_origin + block;
        let band = local_band(exclusions.available_band(at, step, container_bfc), exclusion_inline_origin, inline);
        plans.push(Plan { start: items.len(), end: items.len(), block, band, indent: 0.0, used: 0.0, trailing: 0.0, visible: true, wrapped: false, mandatory: false, truncated: false });
    }
}
fn clamp(plans: &mut Vec<Plan>, limit: Option<u32>) {
    let Some(limit) = limit else { return };
    let limit = usize::try_from(limit.max(1)).unwrap_or(usize::MAX);
    if plans.iter().filter(|p| p.visible).count() <= limit { return; }
    let end = plans.iter().enumerate().filter(|(_, p)| p.visible).nth(limit - 1).map_or(plans.len(), |(i, _)| i + 1);
    plans.truncate(end);
    if let Some(last) = plans.iter_mut().rev().find(|p| p.visible) { last.truncated = true; }
}
#[allow(clippy::too_many_arguments)]
fn plan_baseline(
    ctx: &LayoutCtx<'_>,
    s: &InlineScratch,
    style: &BoxStyle,
    edges: Edges,
    container: PhysicalSize,
    height: f32,
    quirks: bool,
    plan: Plan,
) -> f32 {
    let block = edges.logical.block_start + plan.block;
    let rect = logical_rect(
        edges.logical.inline_start + plan.band.0,
        block,
        plan.band.1 - plan.band.0,
        height,
        container,
        style.writing_mode,
        style.direction,
    );
    let (ascent, _) = metrics(ctx, &s.items, &s.parts_pool, plan, style, height, quirks);
    rect.y + ascent
}

fn render_line(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    input: LineRenderInput<'_>,
    scroll: &mut PhysicalSize,
) -> Option<LineBox> {
    let LineRenderInput { plan, style, edges, container, height, quirks, retain_lines } = input;
    let origin = edges.logical.inline_start + plan.band.0 + plan.indent + align(style, plan);
    let block = edges.logical.block_start + plan.block;
    let (ascent, descent) = metrics(ctx, &s.items, &s.parts_pool, plan, style, height, quirks);
    let line_height = (ascent + descent).max(height);
    let has_atomic_or_oof = s.items[plan.start..plan.end]
        .iter()
        .any(|i| matches!(i, Item::Atomic(_) | Item::Oof(_, _)));
    let (item_start, item_len) = if retain_lines || has_atomic_or_oof {
        emit_line_items(ctx, s, input, origin, block, has_atomic_or_oof, ascent, descent, line_height, scroll)
    } else {
        (0, 0)
    };
    if !plan.visible { return None; }
    let rect = logical_rect(edges.logical.inline_start + plan.band.0, block, plan.band.1 - plan.band.0, line_height, container, style.writing_mode, style.direction);
    Some(LineBox { rect, baseline: ascent, ascent, descent, item_start, item_len, truncated_by_line_clamp: plan.truncated })
}

#[allow(clippy::too_many_arguments)]
fn emit_line_items(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    input: LineRenderInput<'_>,
    origin: f32,
    block: f32,
    has_atomic_or_oof: bool,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
    scroll: &mut PhysicalSize,
) -> (u32, u32) {
    let LineRenderInput { plan, style, edges, container, retain_lines, .. } = input;
    s.line_items.clear();
    build_visuals(&s.items, &s.parts_pool, plan, style.text_align, &mut s.extras, &mut s.visuals);
    s.levels.clear();
    s.levels.extend(s.visuals.iter().map(|e| e.level));
    s.line_ranges.clear();
    for visual in &s.visuals {
        match visual.item {
            Visual::Text(item, part_idx) => {
                if let Some(Item::Text(text)) = s.items.get(item) {
                    let part = text.parts(&s.parts_pool)[part_idx];
                    let base = part.text_base as usize;
                    let start = base.saturating_add(part.run.source_start as usize).min(s.collapsed_buf.len());
                    let end = base.saturating_add(part.run.source_end as usize).min(s.collapsed_buf.len());
                    s.line_ranges.push((start, end.max(start)));
                } else {
                    s.line_ranges.push((0, 0));
                }
            }
            _ => s.line_ranges.push((0, 0)),
        }
    }
    reset_trailing_line_ws_levels(&s.collapsed_buf, style.direction == Direction::Rtl, &s.line_ranges, &mut s.levels);
    visual_reorder_levels_into(&s.levels, &mut s.order);
    let parent = parent_metrics(&ctx.text.fonts, style);
    if retain_lines {
        for span in s.active_spans.iter_mut() {
            span.1 = origin;
        }
    }
    let mut cursor = origin;
    let mut previous_extra = 0.0f32;
    for oi in 0..s.order.len() {
        let entry = s.visuals[s.order[oi]];
        match entry.item {
            Visual::Text(item, part_idx) if retain_lines => {
                emit_text_visual(ctx, s, item, part_idx, entry, cursor, block, container, style, entry.extra == 0.0 && previous_extra == 0.0, parent, line_ascent, line_descent, line_height);
            }
            Visual::Edge(item) if retain_lines => {
                if let Some(Item::Edge(edge)) = s.items.get(item).copied() {
                    emit_edge_visual(s, edge, entry.width, cursor, block, container, style, line_height);
                }
            }
            Visual::Atomic(item) => {
                if let Some(Item::Atomic(atom)) = s.items.get(item).copied() {
                    let shift = vertical_shift(atom.valign, atom.ascent_metric(), atom.descent_metric(), parent, atom.font_size, atom.block.max(line_height), line_ascent, line_descent);
                    let cursor_x = cursor + atom.margin_start + atom.offset_x;
                    let block_y = block + line_ascent - atom.baseline + shift + atom.offset_y;
                    emit_atomic_visual(ctx, s, item, cursor_x, block_y, container, style, retain_lines, scroll);
                }
            }
            _ => {}
        }
        previous_extra = entry.extra;
        cursor += entry.width;
    }
    if retain_lines {
        for (node, start_x, opacity) in &s.active_spans {
            if let Some(node_id) = *node {
                let rect = logical_rect(*start_x, block, (cursor - *start_x).max(0.0), line_height, container, style.writing_mode, style.direction);
                s.line_items.push(LineItem::InlineBoxDecoration { node_id: Some(node_id), rect, margin_offset_x: 0.0, opacity: *opacity });
                s.seen_nodes.push(node_id);
            }
        }
    }
    if has_atomic_or_oof {
        collect_line_oofs(s, plan, origin, block, edges);
    }
    if retain_lines { ctx.fragments.push_line_items(&s.line_items) } else { (0, 0) }
}

#[allow(clippy::too_many_arguments)]
fn emit_edge_visual(
    s: &mut InlineScratch,
    edge: Edge,
    entry_width: f32,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    line_height: f32,
) {
    if edge.width == 0.0 && edge.margin == 0.0 {
        emit_zero_width_edge(s, edge, cursor, block, container, style, line_height);
        return;
    }
    let rect = logical_rect(cursor + edge.margin + edge.offset_x, block + edge.offset_y, (entry_width - edge.margin).max(0.0), line_height, container, style.writing_mode, style.direction);
    s.line_items.push(LineItem::InlineBoxDecoration { node_id: edge.node_id, rect, margin_offset_x: edge.margin, opacity: edge.opacity });
    if let Some(node_id) = edge.node_id { s.seen_nodes.push(node_id); }
}

fn emit_zero_width_edge(
    s: &mut InlineScratch,
    edge: Edge,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    line_height: f32,
) {
    if edge.start {
        s.active_spans.push((edge.node_id, cursor, edge.opacity));
        return;
    }
    let Some(pos) = s.active_spans.iter().rposition(|(node, _, _)| *node == edge.node_id) else {
        return;
    };
    let (node, start_x, opacity) = s.active_spans.remove(pos);
    let Some(node_id) = node else { return; };
    let rect = logical_rect(start_x, block, (cursor - start_x).max(0.0), line_height, container, style.writing_mode, style.direction);
    s.line_items.push(LineItem::InlineBoxDecoration { node_id: Some(node_id), rect, margin_offset_x: 0.0, opacity });
    s.seen_nodes.push(node_id);
}

#[allow(clippy::too_many_arguments)]
fn emit_text_visual(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    item: usize,
    part_idx: usize,
    entry: VisualItem,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    allow_merge: bool,
    parent: ParentMetrics,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
) {
    let Some(Item::Text(atom)) = s.items.get(item) else { return };
    let part = atom.parts(&s.parts_pool)[part_idx];
    let shift = vertical_shift(part.valign, part.ascent, part.descent, parent, part.run.font_size_px, part.line_height, line_ascent, line_descent);
    let start = usize::try_from(part.run.glyph_start).unwrap_or(0);
    let end = start.saturating_add(part.run.glyph_len as usize);
    let src = s.shaped.glyphs.get(start..end).unwrap_or(&[]);
    let extra_shift = shift + part.offset_y;
    let needs_mut = part.tab.is_some()
        || (entry.trim_trailing && part.trailing_len > 0)
        || (entry.extra > 0.0 && part.trailing_len > 0)
        || extra_shift != 0.0;
    let (glyph_start, glyph_len) = if !needs_mut {
        ctx.fragments.push_shaped_glyphs(src, part.run.is_vertical)
    } else {
        s.glyph_tmp.clear();
        s.glyph_tmp.extend_from_slice(src);
        if part.tab.is_some() { set_tab_advance(&mut s.glyph_tmp, entry.width, part.run.is_vertical); }
        if entry.trim_trailing && part.trailing_len > 0 { trim_glyphs(&mut s.glyph_tmp, part.trailing_start, part.trailing_len, part.run.is_vertical); }
        if entry.extra > 0.0 && part.trailing_len > 0 { justify_glyphs(&mut s.glyph_tmp, part.trailing_start, part.trailing_len, entry.extra, part.run.is_vertical); }
        if extra_shift != 0.0 { shift_glyphs(&mut s.glyph_tmp, extra_shift, part.run.is_vertical); }
        ctx.fragments.push_shaped_glyphs(&s.glyph_tmp, part.run.is_vertical)
    };
    let item_block = block + part.offset_y + (line_ascent - part.ascent + shift);
    let rect = logical_rect(cursor + part.offset_x, item_block, entry.width, line_height, container, style.writing_mode, style.direction);
    let can_merge = allow_merge && part.offset_x == 0.0 && part.offset_y == 0.0 && shift == 0.0 && !part.soft_hyphen;
    if let Some(node_id) = part.node_id { s.seen_nodes.push(node_id); }
    if !(can_merge && coalesce_text_run(&mut s.line_items, part, glyph_start, glyph_len, rect, entry.width)) {
        s.line_items.push(LineItem::TextRun { node_id: part.node_id, font_id: part.run.font_id, font_size_px: part.run.font_size_px, glyph_start, glyph_len, source_start: part.run.source_start, source_end: part.run.source_end, x: rect.x, y: rect.y, width: entry.width, is_rtl: part.run.is_rtl, is_vertical: part.run.is_vertical });
    }
}
fn shift_glyphs(glyphs: &mut [ShapedGlyph], shift: f32, vertical: bool) {
    for glyph in glyphs {
        if vertical { glyph.x_offset += shift; } else { glyph.y_offset += shift; }
    }
}
fn coalesce_text_run(items: &mut [LineItem], part: Part, glyph_start: u32, glyph_len: u32, rect: PhysicalRect, width: f32) -> bool {
    if part.run.is_rtl { return false; }
    let Some(LineItem::TextRun { node_id, font_id, font_size_px, glyph_start: prev_start, glyph_len: prev_len, source_end, x, y, width: prev_width, is_rtl, is_vertical, .. }) = items.last_mut() else { return false; };
    if *is_rtl || *is_vertical != part.run.is_vertical { return false; }
    if *node_id != part.node_id || *font_id != part.run.font_id || font_size_px.to_bits() != part.run.font_size_px.to_bits() { return false; }
    if prev_start.checked_add(*prev_len) != Some(glyph_start) || *source_end > part.run.source_start { return false; }
    let aligned = if part.run.is_vertical {
        x.to_bits() == rect.x.to_bits() && (*y + *prev_width - rect.y).abs() < 1e-3
    } else {
        y.to_bits() == rect.y.to_bits() && (*x + *prev_width - rect.x).abs() < 1e-3
    };
    if !aligned { return false; }
    *prev_len = prev_len.saturating_add(glyph_len);
    *prev_width += width;
    *source_end = part.run.source_end;
    true
}

#[allow(clippy::too_many_arguments)]
fn emit_atomic_visual(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    item: usize,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    retain_lines: bool,
    scroll: &mut PhysicalSize,
) {
    let Some(Item::Atomic(atom)) = s.items.get(item) else { return };
    let rect = logical_rect(cursor, block, atom.inline, atom.block, container, style.writing_mode, style.direction);
    let Some(id) = atom.fragment else { return };
    if let Some(fragment) = ctx.fragments.get_mut(id) {
        fragment.border_rect.x = rect.x;
        fragment.border_rect.y = rect.y;
    }
    s.children.push(id);
    *scroll = PhysicalSize { width: scroll.width.max(rect.x + rect.width), height: scroll.height.max(rect.y + rect.height) };
    if retain_lines {
        s.line_items.push(LineItem::AtomicBox { fragment_id: id, x: rect.x, y: rect.y });
    }
}

impl Atomic {
    #[inline]
    fn ascent_metric(&self) -> f32 { self.margin_before + self.baseline }
    #[inline]
    fn descent_metric(&self) -> f32 { self.margin_after + (self.block - self.baseline).max(0.0) }
}

fn collect_line_oofs(s: &mut InlineScratch, plan: Plan, origin: f32, block: f32, edges: Edges) {
    let (mut oof_cursor, mut used) = (origin, plan.indent);
    for i in plan.start..plan.end {
        if let Some(Item::Oof(id, fixed)) = s.items.get(i) {
            s.oofs.push((*id, OofStaticPosition { inline_offset: oof_cursor - edges.border_logical.inline_start, block_offset: block - edges.border_logical.block_start, inline_cb_rect: None }, *fixed));
        } else if let Some(item) = s.items.get(i) {
            let width = item.width(used, &s.parts_pool);
            used += width;
            oof_cursor += width;
        }
    }
}
fn set_tab_advance(glyphs: &mut [ShapedGlyph], width: f32, vertical: bool) { if let Some(glyph) = glyphs.first_mut() { if vertical { glyph.y_advance = width; } else { glyph.x_advance = width; } } }
fn trim_glyphs(glyphs: &mut [ShapedGlyph], start: u16, len: u16, vertical: bool) {
    let s = start as usize;
    let e = s.saturating_add(len as usize).min(glyphs.len());
    for glyph in &mut glyphs[s..e] { if vertical { glyph.y_advance = 0.0; } else { glyph.x_advance = 0.0; } }
}
fn justify_glyphs(glyphs: &mut [ShapedGlyph], start: u16, len: u16, extra: f32, vertical: bool) {
    if len == 0 { return; }
    let each = extra / len as f32;
    let s = start as usize;
    let e = s.saturating_add(len as usize).min(glyphs.len());
    for glyph in &mut glyphs[s..e] { if vertical { glyph.y_advance += each; } else { glyph.x_advance += each; } }
}
fn build_visuals(items: &[Item], pool: &[Part], plan: Plan, align: TextAlign, extras: &mut Vec<f32>, out: &mut Vec<VisualItem>) {
    out.clear();
    let span = plan.end.saturating_sub(plan.start);
    let do_justify = align == TextAlign::Justify && plan.wrapped;
    if do_justify {
        extras.clear();
        extras.resize(span, 0.0);
        let gaps = (plan.start..plan.end).filter(|i| (*i + 1 < plan.end || plan.trailing <= 0.0) && matches!(items.get(*i), Some(Item::Text(t)) if t.trailing_width > 0.0 && t.break_after && t.parts(pool).iter().any(|p| p.trailing_len > 0))).count();
        if gaps > 0 {
            let share = (plan.band.1 - plan.band.0 - plan.indent - (plan.used - plan.trailing).max(0.0)).max(0.0) / gaps as f32;
            for i in plan.start..plan.end {
                let gap = matches!(items.get(i), Some(Item::Text(text)) if text.trailing_width > 0.0 && text.break_after && text.parts(pool).iter().any(|part| part.trailing_len > 0));
                if gap && (i + 1 < plan.end || plan.trailing <= 0.0) { extras[i - plan.start] = share; }
            }
        }
    }
    let mut logical = plan.indent;
    for i in plan.start..plan.end {
        match items.get(i) {
            Some(Item::Text(text)) => {
                if text.conditional_hyphen && !(i + 1 == plan.end && (plan.end < items.len() || plan.wrapped)) { continue; }
                for (part_index, part) in text.parts(pool).iter().enumerate() {
                if part.soft_hyphen && !(i + 1 == plan.end && (plan.end < items.len() || plan.wrapped)) { continue; }
                let trim_trailing = i + 1 == plan.end && plan.trailing > 0.0 && part.trailing_width > 0.0;
                let trimmed = if trim_trailing { part.trailing_width } else { 0.0 };
                let extra = if !do_justify || part.trailing_len == 0 || trim_trailing { 0.0 } else { extras[i - plan.start] };
                let width = (part.width(logical) - trimmed).max(0.0) + extra;
                out.push(VisualItem { level: part.level, width, extra, trim_trailing, item: Visual::Text(i, part_index) });
                logical += width;
                }
            }
            Some(Item::Edge(edge)) => { out.push(VisualItem { level: edge.level, width: edge.width, extra: 0.0, trim_trailing: false, item: Visual::Edge(i) }); logical += edge.width; }
            Some(Item::Atomic(atom)) => { let width = atom.inline + atom.margin_start + atom.margin_end; out.push(VisualItem { level: atom.level, width, extra: 0.0, trim_trailing: false, item: Visual::Atomic(i) }); logical += width; }
            _ => {}
        }
    }
}
#[derive(Clone, Copy)]
struct ParentMetrics { ascent: f32, descent: f32, x_height: f32 }
fn style_font_metrics(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle) -> wave_text::fonts::FontMetrics {
    let families: smallvec::SmallVec<[&str; 8]> = style.font_families.iter().map(String::as_str).collect();
    let id = fonts.resolve_detailed(&families, style.generic_family, style.font_weight, style.font_style, style.font_stretch, None).map(|resolved| resolved.id);
    id.and_then(|id| fonts.metrics(id, style.font_size)).unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(style.font_size))
}
fn style_metrics(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle) -> (f32, f32, f32) {
    let families: smallvec::SmallVec<[&str; 8]> = style.font_families.iter().map(String::as_str).collect();
    let id = fonts.resolve_detailed(&families, style.generic_family, style.font_weight, style.font_style, style.font_stretch, None).map(|resolved| resolved.id);
    part_metrics(fonts, id, style)
}
fn parent_metrics(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle) -> ParentMetrics {
    let m = style_font_metrics(fonts, style);
    ParentMetrics { ascent: m.ascent, descent: m.descent, x_height: m.x_height }
}
#[allow(clippy::too_many_arguments)]
fn vertical_shift(valign: VerticalAlign, ascent: f32, descent: f32, parent: ParentMetrics, font_size: f32, line_height: f32, line_ascent: f32, line_descent: f32) -> f32 {
    match valign {
        VerticalAlign::Baseline => 0.0,
        VerticalAlign::Sub => 0.2 * font_size,
        VerticalAlign::Super => -0.33 * font_size,
        VerticalAlign::Length(px) => -px,
        VerticalAlign::Percent(pct) => -pct * line_height,
        VerticalAlign::Middle => -parent.x_height * 0.5 - (descent - ascent) * 0.5,
        VerticalAlign::TextTop => ascent - parent.ascent,
        VerticalAlign::TextBottom => parent.descent - descent,
        VerticalAlign::Top => ascent - line_ascent,
        VerticalAlign::Bottom => line_descent - descent,
    }
}
fn line_metrics(fonts: &wave_text::fonts::FontRegistry, items: &[Item], pool: &[Part], plan: Plan, style: &BoxStyle, height: f32, quirks: bool) -> (f32, f32) {
    if quirks && plan.start == plan.end { return (0.0, 0.0); }
    let parent = parent_metrics(fonts, style);
    let (mut ascent, mut descent) = if quirks { (0.0, 0.0) } else { let (a, d, _) = style_metrics(fonts, style); (a, d) };
    for item in items.get(plan.start..plan.end).unwrap_or(&[]) {
        match item {
            Item::Text(text) => for part in text.parts(pool) {
                let shift = vertical_shift(part.valign, part.ascent, part.descent, parent, part.run.font_size_px, part.line_height, 0.0, 0.0);
                ascent = ascent.max(part.ascent - shift);
                descent = descent.max(part.descent + shift);
                if matches!(part.valign, VerticalAlign::Top) {
                    ascent = ascent.max(part.ascent + part.descent);
                } else if matches!(part.valign, VerticalAlign::Bottom) {
                    descent = descent.max(part.ascent + part.descent);
                }
            },
            Item::Atomic(atom) => {
                let (a, d) = (atom.ascent_metric(), atom.descent_metric());
                let shift = vertical_shift(atom.valign, a, d, parent, atom.font_size, atom.block.max(height), 0.0, 0.0);
                ascent = ascent.max(a - shift);
                descent = descent.max(d + shift);
                if matches!(atom.valign, VerticalAlign::Top) {
                    ascent = ascent.max(a + d);
                } else if matches!(atom.valign, VerticalAlign::Bottom) {
                    descent = descent.max(a + d);
                }
            }
            _ => {}
        }
    }
    let (ascent, descent) = (ascent.max(0.0), descent.max(0.0));
    let extra = (height - (ascent + descent)).max(0.0) * 0.5;
    (ascent + extra, descent + extra)
}
fn metrics(ctx: &LayoutCtx<'_>, items: &[Item], pool: &[Part], plan: Plan, style: &BoxStyle, height: f32, quirks: bool) -> (f32, f32) {
    line_metrics(&ctx.text.fonts, items, pool, plan, style, height, quirks)
}
fn align(style: &BoxStyle, plan: Plan) -> f32 {
    let free = (plan.band.1 - plan.band.0 - plan.indent - (plan.used - plan.trailing).max(0.0)).max(0.0);
    match style.text_align {
        TextAlign::Center => free * 0.5,
        TextAlign::End => free,
        TextAlign::Left if style.direction == Direction::Rtl && !style.writing_mode.is_vertical() => free,
        TextAlign::Right if style.direction == Direction::Ltr && !style.writing_mode.is_vertical() => free,
        _ => 0.0
    }
}
fn logical_rect(inline: f32, block: f32, inline_size: f32, block_size: f32, container: PhysicalSize, mode: WritingMode, direction: Direction) -> PhysicalRect {
    LogicalRect { origin: LogicalPoint { inline, block }, size: LogicalSize { inline: inline_size.max(0.0), block: block_size.max(0.0) } }.to_physical(container, mode, direction)
}
fn line_height(style: &BoxStyle, items: &[Item], pool: &[Part], fonts: &wave_text::fonts::FontRegistry) -> f32 {
    let (_, _, root_height) = style_metrics(fonts, style);
    let mut height = root_height.max(0.0);
    for item in items {
        match item {
            Item::Text(text) => for part in text.parts(pool) { height = height.max(part.line_height); },
            Item::Atomic(atom) => height = height.max(atom.block).max(atom.ascent_metric() + atom.descent_metric()),
            _ => {}
        }
    }
    height
}
fn root_inline_plan(style: &BoxStyle, available: f32, basis: f32, pb: f32) -> (f32, f32, f32) {
    let vertical = style.writing_mode.is_vertical();
    let (value, min, max) = if vertical { (style.height, style.min_height, style.max_height) } else { (style.width, style.min_width, style.max_width) };
    let resolve = |value: LengthPctAuto| value.resolve(Some(basis)).filter(|v| v.is_finite()).map(|v| if style.box_sizing == BoxSizing::BorderBox { (v - pb).max(0.0) } else { v.max(0.0) });
    let min = resolve(min).unwrap_or(0.0);
    let max = resolve(max).unwrap_or(f32::INFINITY).max(min);
    let raw = style.margin.map(|v| v.resolve(Some(basis)).filter(|v| v.is_finite()));
    let (first_raw, second_raw) = if vertical { (raw[0], raw[2]) } else { (raw[3], raw[1]) };
    let first0 = first_raw.unwrap_or(0.0);
    let second0 = second_raw.unwrap_or(0.0);
    let explicit = resolve(value);
    let content = match explicit {
        Some(w) => w.max(min).min(max),
        None => (available - first0 - second0 - pb).max(0.0).max(min).min(max),
    };
    let auto_allowed = matches!(style.display, crate::style_extract::DisplayMode::Block | crate::style_extract::DisplayMode::ListItem | crate::style_extract::DisplayMode::FlowRoot | crate::style_extract::DisplayMode::TableCell);
    let (first, second) = if auto_allowed {
        let free = available - (content + pb) - first0 - second0;
        solve_auto_margins(first_raw, second_raw, free, style.direction)
    } else {
        (first0, second0)
    };
    (content, first, second)
}
fn bound_inline_height(value: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: BoxSizing) -> Option<f32> {
    value.resolve(basis).filter(|v| v.is_finite()).map(|v| match sizing { BoxSizing::BorderBox => (v.max(0.0) - pb).max(0.0), BoxSizing::ContentBox => v.max(0.0) })
}
fn root_block_size(style: &BoxStyle, space: &ConstraintSpace, pb: f32, mode: WritingMode) -> f32 {
    let value = if mode.is_vertical() { style.width } else { style.height };
    let basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    value.resolve(basis).filter(|v| v.is_finite()).map(|v| if style.box_sizing == BoxSizing::BorderBox { (v - pb).max(0.0) } else { v.max(0.0) }).unwrap_or(0.0)
}
fn recompute_logical(edges: &mut Edges, mode: WritingMode, direction: Direction) {
    let p = edges.padding.to_logical(mode, direction);
    let b = edges.border.to_logical(mode, direction);
    edges.border_logical = b;
    edges.logical = LogicalEdges { inline_start: p.inline_start + b.inline_start, inline_end: p.inline_end + b.inline_end, block_start: p.block_start + b.block_start, block_end: p.block_end + b.block_end };
    edges.margin_logical = edges.margin.to_logical(mode, direction);
}
fn edges(style: &BoxStyle, basis: f32, mode: WritingMode, direction: Direction) -> Edges {
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let p = padding.to_logical(mode, direction);
    let b = border.to_logical(mode, direction);
    Edges { padding, border, margin, logical: LogicalEdges { inline_start: p.inline_start + b.inline_start, inline_end: p.inline_end + b.inline_end, block_start: p.block_start + b.block_start, block_end: p.block_end + b.block_end }, border_logical: b, margin_logical: margin.to_logical(mode, direction) }
}
fn inline_edge(node_id: Option<NodeId>, s: &BoxStyle, basis: f32, start: bool, wrap: bool, offset_x: f32, offset_y: f32) -> Edge {
    let p = padding(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let b = phys(s.border).to_logical(s.writing_mode, s.direction);
    let m = margins(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let (width, margin) = if start { (p.inline_start + b.inline_start + m.inline_start, m.inline_start) } else { (p.inline_end + b.inline_end + m.inline_end, m.inline_end) };
    Edge { node_id, width, margin, opacity: s.opacity, level: u8::from(s.direction == Direction::Rtl), break_after: !start && wrap, start, offset_x, offset_y }
}

fn phys_extent(padding: PhysicalEdges, border: PhysicalEdges, mode: WritingMode, direction: Direction) -> LogicalEdges {
    let p = padding.to_logical(mode, direction);
    let b = border.to_logical(mode, direction);
    LogicalEdges { inline_start: p.inline_start + b.inline_start, inline_end: p.inline_end + b.inline_end, block_start: p.block_start + b.block_start, block_end: p.block_end + b.block_end }
}
fn extents(edges: LogicalEdges) -> (f32, f32) { (edges.inline_start + edges.inline_end, edges.block_start + edges.block_end) }
fn padding(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    let [top, right, bottom, left] = style.padding.map(|v| v.resolve_or_zero(basis).max(0.0));
    PhysicalEdges { top, right, bottom, left }
}
fn margins(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    let [top, right, bottom, left] = style.margin.map(|v| v.resolve(basis).filter(|v| v.is_finite()).unwrap_or(0.0));
    PhysicalEdges { top, right, bottom, left }
}
fn phys(values: [f32; 4]) -> PhysicalEdges { PhysicalEdges { top: values[0].max(0.0), right: values[1].max(0.0), bottom: values[2].max(0.0), left: values[3].max(0.0) } }
fn axis_size(value: LengthPctAuto, min: LengthPctAuto, max: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: crate::style_extract::BoxSizing, intrinsic: f32) -> f32 {
    let resolve = |value: LengthPctAuto| value.resolve(basis).filter(|v| v.is_finite()).map(|v| if sizing == crate::style_extract::BoxSizing::BorderBox { (v - pb).max(0.0) } else { v.max(0.0) });
    let min = resolve(min).unwrap_or(0.0);
    resolve(value).unwrap_or(intrinsic.max(0.0)).max(min).min(resolve(max).unwrap_or(f32::INFINITY).max(min))
}
fn content(text: &str, mode: wave_text::bidi_segment::WhiteSpaceMode) -> bool {
    text.chars().any(|c| !c.is_whitespace()) || (!mode.collapses_spaces() && !text.is_empty()) || text.contains('\n')
}
fn mandatory_char(c: char) -> bool { matches!(c, '\n' | '\u{2028}' | '\u{2029}') }
fn oof(style: &BoxStyle) -> bool { matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) }
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::box_tree::BoxTree;
    use crate::context::{FloatBandSide, FloatExclusion};
    use crate::fragment::{FragmentTree, LayoutCache};
    use crate::style_extract::{LengthPct, OverflowWrap, WordBreak};
    use wave_text::bidi_segment::WhiteSpaceMode;
    use wave_text::TextContext;
    fn root(tree: &mut BoxTree, style: BoxStyle) -> BoxId { let id = tree.alloc_box_with_style(BoxKind::Block, None, style); tree.set_root(id); id }
    fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) { let sid = tree.push_style(style); let id = tree.alloc_synthetic_text(value.into(), sid); tree.append_child(parent, id); }
    fn run(tree: &BoxTree, root: BoxId, width: f32, ex: &mut ExclusionSpace) -> (FragmentTree, FragmentId) {
        let mut tx = TextContext::new();
        run_with_text(tree, root, width, ex, &mut tx)
    }
    fn run_with_text(tree: &BoxTree, root: BoxId, width: f32, ex: &mut ExclusionSpace, tx: &mut TextContext) -> (FragmentTree, FragmentId) {
        let (mut frags, mut cache) = (FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(width, 300.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let id = { let mut ctx = LayoutCtx::new(None, tree, tx, &mut frags, &mut cache); layout_inline(&mut ctx, root, &space, ex) }; (frags, id)
    }
    fn lines(tree: &FragmentTree, root: FragmentId) -> &[LineBox] { tree.get(root).map_or(&[], |f| tree.lines_for(f)) }
    #[test] fn wraps_multi_word_text_narrower_than_wide_space() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() }); text(&mut tree, root, "one two three four", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (small, s) = run(&tree, root, 30.0, &mut ExclusionSpace::new()); let (wide, w) = run(&tree, root, 100.0, &mut ExclusionSpace::new());
        assert!(lines(&small, s).len() > lines(&wide, w).len());
    }
    #[test] fn center_and_right_alignment_shift_text() {
        for (align, want) in [(TextAlign::Center, 47.0), (TextAlign::Right, 94.0)] {
            let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), text_align: align, ..BoxStyle::default() }); text(&mut tree, root, "a", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
            let (frags, id) = run(&tree, root, 100.0, &mut ExclusionSpace::new());
            let x = frags.line_items(&lines(&frags, id)[0]).iter().find_map(|i| if let LineItem::TextRun { x, .. } = i { Some(*x) } else { None }).unwrap_or(-1.0);
            assert!((x - want).abs() < 1e-3);
        }
    }
    #[test] fn float_narrows_first_two_lines() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() }); text(&mut tree, root, "a a a a a a a a a", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let mut ex = ExclusionSpace::new(); ex.add_float(FloatExclusion { rect: LogicalRect { origin: LogicalPoint { inline: 0.0, block: 0.0 }, size: LogicalSize { inline: 20.0, block: 24.0 } }, side: FloatBandSide::Left });
        let (frags, id) = run(&tree, root, 60.0, &mut ex); let output = lines(&frags, id);
        assert!(output.len() >= 3); assert!((output[0].rect.width - 40.0).abs() < 1e-3); assert!((output[1].rect.width - 40.0).abs() < 1e-3); assert!((output[2].rect.width - 60.0).abs() < 1e-3);
    }
    #[test] fn line_clamp_truncates_four_lines_to_two() {
        let mut tree = BoxTree::new(); let ws = WhiteSpaceMode::PreLine; let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), line_clamp: Some(2), white_space: ws, ..BoxStyle::default() });
        text(&mut tree, root, "one\ntwo\nthree\nfour", BoxStyle { font_size: 10.0, white_space: ws, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root, 200.0, &mut ExclusionSpace::new());
        assert_eq!(lines(&frags, id).len(), 2); assert!(lines(&frags, id)[1].truncated_by_line_clamp); }
    #[test] fn bidi_control_only_inline_emits_no_lines() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle::default());
        let inline = tree.alloc_box_with_style(BoxKind::Inline, None, BoxStyle::default()); tree.append_child(root, inline);
        text(&mut tree, inline, "\u{200E}\u{2066}\u{2069}", BoxStyle::default());
        let (frags, id) = run(&tree, root, 100.0, &mut ExclusionSpace::new()); assert!(lines(&frags, id).is_empty());
    }
    #[test] fn intrinsic_min_content_is_at_most_max_content() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, text_indent: LengthPct::Px(3.0), ..BoxStyle::default() }); text(&mut tree, root, "two words", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (mut tx, mut frags, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(100.0, 100.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let mut ctx = LayoutCtx::new(None, &tree, &mut tx, &mut frags, &mut cache); let sizes = measure_inline(&mut ctx, root, &space);
        assert!(sizes.min_content <= sizes.max_content); }
    #[test] fn coalesces_adjacent_ltr_text_runs_on_same_line() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut tree, root, "one two three four five", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root, 200.0, &mut ExclusionSpace::new());
        let items = frags.line_items(&lines(&frags, id)[0]);
        assert_eq!(items.len(), 1);
        let LineItem::TextRun { glyph_start, glyph_len, width, .. } = items[0] else { panic!("expected coalesced text run") };
        assert_eq!(glyph_len, 23); assert!((width - 138.0).abs() < 1e-3);
        let glyphs = &frags.glyphs()[glyph_start as usize..(glyph_start + glyph_len) as usize];
        assert_eq!(glyphs.len(), 23);
        for (index, (glyph, byte)) in glyphs.iter().zip(b"one two three four five").enumerate() {
            assert_eq!(glyph.glyph_id, u32::from(*byte));
            assert_eq!(glyph.cluster, u32::try_from(index).expect("cluster fits u32"));
        }
        let advance: f32 = glyphs.iter().map(|glyph| glyph.advance).sum();
        assert!((advance - width).abs() < 1e-3);
    }
    #[test] fn justified_gaps_prevent_text_run_coalescing() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), text_align: TextAlign::Justify, ..BoxStyle::default() });
        text(&mut tree, root, "one two three four five", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root, 75.0, &mut ExclusionSpace::new());
        let output = lines(&frags, id); assert!(output.len() >= 2);
        let items = frags.line_items(&output[0]);
        assert_eq!(items.len(), 2);
        let widths: Vec<f32> = items.iter().map(|item| if let LineItem::TextRun { width, .. } = item { *width } else { 0.0 }).collect();
        assert!(widths[0] > 24.0); assert!((widths.iter().sum::<f32>() - output[0].rect.width).abs() < 1e-3);
    }
    fn real_font_bytes(name: &str) -> Option<Vec<u8>> {
        let candidates = [format!("packages/engine/public/fonts/{name}"), format!("../../engine/public/fonts/{name}")];
        candidates.iter().find_map(|path| std::fs::read(path).ok())
    }
    #[test] fn default_font_cache_matches_per_char_resolution() {
        use wave_text::fonts::{FontStyle, GenericFamily};
        let Some(bytes) = real_font_bytes("Arimo.ttf") else { return };
        let style = BoxStyle { generic_family: GenericFamily::SansSerif, ..BoxStyle::default() };
        let style_id = StyleId(0);
        let direct = |registry: &wave_text::fonts::FontRegistry, ch: char| {
            registry.resolve_detailed(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, 100.0, Some(ch)).map(|resolved| resolved.id)
        };
        let empty_registry = wave_text::fonts::FontRegistry::new();
        let mut empty_cache = AsciiFontCache::default();
        empty_cache.sync(&empty_registry);
        assert_eq!(empty_cache.resolve(&empty_registry, style_id, &style, Some('a')), direct(&empty_registry, 'a'));
        let mut single = wave_text::fonts::FontRegistry::new();
        single.register_font_bytes(bytes.clone(), Some("Only"), Vec::new()).expect("font registers");
        single.set_generic_family(GenericFamily::SansSerif, "Only");
        let mut single_cache = AsciiFontCache::default();
        single_cache.sync(&single);
        for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
            assert_eq!(single_cache.resolve(&single, style_id, &style, Some(ch)), direct(&single, ch), "single char={ch:?}");
        }
        let mut multi = wave_text::fonts::FontRegistry::new();
        multi.register_font_bytes(bytes.clone(), Some("Sans"), vec![wave_text::fonts::UnicodeRange { start: 0x61, end: 0x61 }]).expect("font registers");
        multi.register_font_bytes(bytes, Some("Sans"), vec![wave_text::fonts::UnicodeRange { start: 0x62, end: 0x62 }]).expect("font registers");
        multi.set_generic_family(GenericFamily::SansSerif, "Sans");
        let mut cache = AsciiFontCache::default();
        cache.sync(&multi);
        for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
            assert_eq!(cache.resolve(&multi, style_id, &style, Some(ch)), direct(&multi, ch), "multi char={ch:?}");
        }
        assert_eq!(cache.resolve(&multi, style_id, &style, Some('a')).map(FontId::index), Some(0));
        assert_eq!(cache.resolve(&multi, style_id, &style, Some('b')).map(FontId::index), Some(1));
        assert_eq!(cache.resolve(&multi, style_id, &style, Some(' ')).map(FontId::index), None);
    }
    #[test] fn different_nodes_or_font_sizes_do_not_coalesce() {
        let mut tree = BoxTree::new(); let node_root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let style = BoxStyle { font_size: 10.0, ..BoxStyle::default() };
        let first_style = tree.push_style(style.clone());
        let second_style = tree.push_style(style);
        let first = tree.alloc_synthetic_text("one ".into(), first_style);
        if let Some(node) = tree.get_mut(first) { node.node_id = NodeId::from_index(0); }
        tree.append_child(node_root, first);
        let second = tree.alloc_synthetic_text("two".into(), second_style);
        if let Some(node) = tree.get_mut(second) { node.node_id = NodeId::from_index(1); }
        tree.append_child(node_root, second);
        let (frags, id) = run(&tree, node_root, 200.0, &mut ExclusionSpace::new());
        let items = frags.line_items(&lines(&frags, id)[0]);
        assert_eq!(items.len(), 2);
        let nodes: Vec<Option<NodeId>> = items.iter().filter_map(|item| if let LineItem::TextRun { node_id, .. } = item { Some(*node_id) } else { None }).collect();
        assert_eq!(nodes, [NodeId::from_index(0), NodeId::from_index(1)]);
        let mut size_tree = BoxTree::new(); let size_root = root(&mut size_tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut size_tree, size_root, "one ", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        text(&mut size_tree, size_root, "two", BoxStyle { font_size: 20.0, ..BoxStyle::default() });
        let (frags, id) = run(&size_tree, size_root, 200.0, &mut ExclusionSpace::new());
        let items = frags.line_items(&lines(&frags, id)[0]);
        assert_eq!(items.len(), 2);
        assert!(matches!(items[0], LineItem::TextRun { font_size_px, .. } if font_size_px.to_bits() == 10.0f32.to_bits()));
        assert!(matches!(items[1], LineItem::TextRun { font_size_px, .. } if font_size_px.to_bits() == 20.0f32.to_bits()));
    }
    fn find_frag(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> Option<FragmentId> {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if frags.get(id).is_some_and(|fragment| fragment.box_id == box_id) { return Some(id); }
            stack.extend(frags.children(id));
        }
        None
    }
    #[test] fn font_selection_uses_style_family_and_weight() {
        use wave_text::fonts::FontFaceDescriptors;
        let Some(bytes) = real_font_bytes("Arimo.ttf") else { return };
        for (weight, expected) in [(400.0, 0u32), (700.0, 1u32)] {
            let mut fonts = wave_text::fonts::FontRegistry::new();
            let regular = FontFaceDescriptors { family: Some("Pick".into()), weight_min: Some(400.0), weight_max: Some(400.0), ..Default::default() };
            let bold = FontFaceDescriptors { family: Some("Pick".into()), weight_min: Some(700.0), weight_max: Some(700.0), ..Default::default() };
            fonts.register_font_with_descriptors(bytes.clone(), regular).expect("regular");
            fonts.register_font_with_descriptors(bytes.clone(), bold).expect("bold");
            let mut tree = BoxTree::new();
            let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec!["Pick".to_string()].into_boxed_slice(), font_weight: weight, ..BoxStyle::default() };
            let root_id = root(&mut tree, style.clone());
            text(&mut tree, root_id, "hello", style);
            let mut tx = TextContext::new();
            tx.fonts = fonts;
            let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
            let items = frags.line_items(&lines(&frags, id)[0]);
            let font_id = items.iter().find_map(|item| if let LineItem::TextRun { font_id, .. } = item { Some(*font_id) } else { None }).expect("text run");
            assert_eq!(font_id, expected, "weight={weight}");
        }
    }
    #[test] fn centered_inline_only_block_solves_auto_margins_and_min_height() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { display: crate::style_extract::DisplayMode::Block, width: LengthPctAuto::Px(100.0), min_height: LengthPctAuto::Px(50.0), margin: [LengthPctAuto::Px(0.0), LengthPctAuto::Auto, LengthPctAuto::Px(0.0), LengthPctAuto::Auto], font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() };
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "hi", style);
        let (frags, id) = run(&tree, root_id, 300.0, &mut ExclusionSpace::new());
        let fragment = frags.get(id).expect("fragment");
        let margin = fragment.margin(&frags);
        assert!((margin.left - 100.0).abs() < 1e-3);
        assert!((margin.right - 100.0).abs() < 1e-3);
        assert!((fragment.border_rect.height - 50.0).abs() < 1e-3);
    }
    #[test] fn multi_line_inline_block_keeps_auto_height() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let sid = tree.push_style(BoxStyle { display: crate::style_extract::DisplayMode::InlineBlock, width: LengthPctAuto::Px(80.0), font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let inline_block = tree.alloc_box_with_style(BoxKind::InlineBlock, None, BoxStyle { display: crate::style_extract::DisplayMode::InlineBlock, width: LengthPctAuto::Px(80.0), font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let text_sid = tree.push_style(BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let text_id = tree.alloc_synthetic_text("one two three four five".into(), text_sid);
        tree.append_child(inline_block, text_id);
        tree.append_child(root_id, inline_block);
        let _ = sid;
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let atomic = find_frag(&frags, id, inline_block).expect("atomic fragment");
        let fragment = frags.get(atomic).expect("fragment");
        assert!(fragment.border_rect.height > 12.0, "height={}", fragment.border_rect.height);
        assert!(frags.lines_for(fragment).len() >= 2);
    }
    #[test] fn vertical_align_baseline_places_atomic_bottom_on_text_baseline() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let image = tree.alloc_box_with_style(BoxKind::Replaced, None, BoxStyle { width: LengthPctAuto::Px(10.0), height: LengthPctAuto::Px(10.0), ..BoxStyle::default() });
        tree.append_child(root_id, image);
        text(&mut tree, root_id, "hello", BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let line = lines(&frags, id)[0];
        let atomic = find_frag(&frags, id, image).expect("atomic fragment");
        let fragment = frags.get(atomic).expect("fragment");
        assert!(fragment.border_rect.y > 0.5, "atomic y={}", fragment.border_rect.y);
        assert!((fragment.border_rect.y + fragment.border_rect.height - line.baseline).abs() < 1e-3, "y={} h={} baseline={}", fragment.border_rect.y, fragment.border_rect.height, line.baseline);
    }
    #[test] fn word_break_and_overflow_wrap_split_long_words() {
        for (label, style) in [
            ("normal", BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() }),
            ("break-all", BoxStyle { font_size: 10.0, line_height: Some(12.0), word_break: WordBreak::BreakAll, ..BoxStyle::default() }),
            ("anywhere", BoxStyle { font_size: 10.0, line_height: Some(12.0), overflow_wrap: OverflowWrap::Anywhere, ..BoxStyle::default() }),
            ("break-word", BoxStyle { font_size: 10.0, line_height: Some(12.0), overflow_wrap: OverflowWrap::BreakWord, ..BoxStyle::default() }),
        ] {
            let mut tree = BoxTree::new();
            let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
            text(&mut tree, root_id, "abcdefghij", style);
            let (frags, id) = run(&tree, root_id, 25.0, &mut ExclusionSpace::new());
            let count = lines(&frags, id).len();
            if label == "normal" { assert_eq!(count, 1, "normal should not split"); }
            else { assert!(count > 1, "{label} lines={count}"); }
        }
    }
    #[test] fn float_wrap_advances_below_float_when_first_item_does_not_fit() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let item = tree.alloc_box_with_style(BoxKind::InlineBlock, None, BoxStyle { display: crate::style_extract::DisplayMode::InlineBlock, width: LengthPctAuto::Px(50.0), height: LengthPctAuto::Px(10.0), ..BoxStyle::default() });
        tree.append_child(root_id, item);
        let mut ex = ExclusionSpace::new();
        ex.add_float(FloatExclusion { rect: LogicalRect { origin: LogicalPoint { inline: 0.0, block: 0.0 }, size: LogicalSize { inline: 60.0, block: 24.0 } }, side: FloatBandSide::Left });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ex);
        let atomic = find_frag(&frags, id, item).expect("atomic fragment");
        let fragment = frags.get(atomic).expect("fragment");
        assert!(fragment.border_rect.y >= 24.0 - 1e-3, "y={}", fragment.border_rect.y);
    }
    #[test] fn text_box_is_self_contained() {
        let mut tree = BoxTree::new();
        let sid = tree.push_style(BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let root_id = tree.alloc_synthetic_text("hello".into(), sid);
        tree.set_root(root_id);
        let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        assert_eq!(lines(&frags, id).len(), 1);
        assert!(!frags.glyphs().is_empty());
    }
    #[test] fn line_height_normal_uses_font_metrics() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: None, ..BoxStyle::default() });
        text(&mut tree, root_id, "hi", BoxStyle { font_size: 10.0, line_height: None, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        assert!((lines(&frags, id)[0].rect.height - 10.0).abs() < 1e-3);
    }
    #[test] fn soft_hyphen_breaks_and_renders_hyphen() {
        let Some(bytes) = real_font_bytes("Arimo.ttf") else { return };
        let mut tree = BoxTree::new();
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec!["Arimo".to_string()].into_boxed_slice(), ..BoxStyle::default() };
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "abcdefgh\u{00AD}ijkl", style);
        let mut tx = TextContext::new();
        tx.fonts.register_font_bytes(bytes, Some("Arimo"), Vec::new()).expect("font");
        let (frags, id) = run_with_text(&tree, root_id, 50.0, &mut ExclusionSpace::new(), &mut tx);
        let output = lines(&frags, id);
        assert!(output.len() >= 2, "lines={}", output.len());
        let first = frags.line_items(&output[0]);
        assert!(first.len() >= 2, "first line items={}", first.len());
    }
    #[test] fn vertical_align_super_shifts_text_run() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let sup_style = BoxStyle { font_size: 10.0, line_height: Some(12.0), vertical_align: VerticalAlign::Super, ..BoxStyle::default() };
        text(&mut tree, root_id, "x", sup_style);
        let (frags, _id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        let glyph = frags.glyphs()[0];
        assert!(glyph.y_offset < 0.0, "y_offset={}", glyph.y_offset);
    }
}
}
pub use inner::{layout_inline, measure_inline, InlineScratch};
