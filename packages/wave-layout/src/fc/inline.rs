// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline formatting, intrinsic sizing, line breaking, and glyph placement.
#[rustfmt::skip]
mod inner {
use wave_dom::flat_tree::for_each_flat_child;
use wave_dom::NodeKind;
use wave_text::bidi_segment::{
    collapse_whitespace_into_ascii_flag, line_break_opportunities_known_ascii, next_tab_stop,
    resolve_bidi_runs_known_ascii, visual_reorder_levels_into, BidiRun, BreakOpportunity,
};
use wave_text::fonts::{FontId, FontStyle, GenericFamily};
use wave_text::shape::{ShapedBuffer, ShapedGlyph, ShapedRun, ShapeRunParams};
use crate::box_tree::{BoxKind, BoxTree, StyleId};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, FragmentPayload, LineBox, LineItem};
use crate::geometry::{Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, FloatSide, LengthPctAuto, PositionKind, TextAlign};
use crate::{BoxId, FragmentId};
const FIT_SLACK: f32 = 1e-3;
type NodeId = wave_dom::NodeId;

const FONT_CACHE_UNSET: u32 = u32::MAX;
const FONT_CACHE_NONE: u32 = u32::MAX - 1;

/// Fixed zero-allocation cache of default sans-serif ASCII font resolutions.
struct AsciiFontCache {
    generation: u32,
    len: usize,
    slots: [u32; 129],
}

impl Default for AsciiFontCache {
    fn default() -> Self {
        Self { generation: u32::MAX, len: usize::MAX, slots: [FONT_CACHE_UNSET; 129] }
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
            self.slots.fill(FONT_CACHE_UNSET);
        }
    }

    #[inline]
    fn resolve(&mut self, fonts: &wave_text::fonts::FontRegistry, ch: Option<char>) -> Option<FontId> {
        if self.len == 0 {
            return None;
        }
        if self.len == 1 {
            return FontId::from_index(0);
        }
        let slot = match ch {
            Some(c) if (c as u32) < 128 => c as usize,
            None => 128,
            Some(_) => {
                return fonts.resolve(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, ch);
            }
        };
        let cached = self.slots[slot];
        if cached != FONT_CACHE_UNSET {
            return if cached == FONT_CACHE_NONE { None } else { FontId::from_index(cached) };
        }
        let font = fonts.resolve(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, ch);
        self.slots[slot] = font.map_or(FONT_CACHE_NONE, FontId::index);
        font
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
}
#[derive(Clone, Copy)]
struct RawText { node_id: Option<NodeId>, start: u32, len: u32, style_id: StyleId, is_ascii: bool }
#[derive(Clone, Copy)]
enum Raw { Text(RawText), Edge(Edge, bool), Atomic(BoxId), Oof(BoxId, bool) }
#[derive(Clone, Copy)]
enum Visit { Enter(BoxId), Exit(Edge) }
#[derive(Clone, Copy)]
enum DomVisit { Enter(NodeId, StyleId), Exit(Edge) }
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
}
#[derive(Clone, Copy)]
struct TextAtom { part_start: u32, part_len: u16, trailing_width: f32, visible: bool, break_after: bool, mandatory: bool }
#[derive(Clone, Copy)]
struct Atomic { fragment: Option<FragmentId>, size: PhysicalSize, padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, inline: f32, block: f32, margin_start: f32, margin_end: f32, level: u8 }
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
    level: u8,
    trim: usize,
    fonts: &'a wave_text::fonts::FontRegistry,
    font_generation: u32,
    is_vertical: bool,
    ascii_font: Option<(u32, &'a [u8], u32)>,
    shaper: &'a mut wave_text::shape::Shaper,
    out: &'a mut ShapedBuffer,
    parts_pool: &'a mut Vec<Part>,
    trailing: &'a mut f32,
    advance_only: bool,
}
struct PlanInput<'a> {
    items: &'a [Item],
    parts_pool: &'a [Part],
    space: &'a ConstraintSpace,
    exclusions: &'a ExclusionSpace,
    inline: f32,
    block_origin: f32,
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
    shape_items(ctx, &mut s, true);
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
    let edges = edges(style, basis, mode, direction);
    let (pb_inline, pb_block) = extents(edges.logical);
    let available = space.fixed_inline.unwrap_or(space.available.inline).max(0.0);
    let inline = root_inline_size(style, space, available, pb_inline, edges.margin_logical);
    let border_inline = inline + pb_inline;
    let mut s = ctx.inline_scratch.take().unwrap_or_else(|| Box::new(InlineScratch::default()));
    s.clear_for_pass();
    collect(ctx, box_id, space, &mut s);
    let definitely_below_band = space.abs_block_y > space.keep_inline_band.1;
    shape_items(ctx, &mut s, definitely_below_band);
    for idx in 0..s.items.len() {
        let Item::Pending(id) = s.items[idx] else { continue };
        let mut atom = atomic_dimensions(ctx, id, space, mode);
        let mut child_space = space.clone();
        child_space.fixed_inline = Some(atom.inline);
        child_space.fixed_block = Some(atom.block);
        child_space.available = LogicalSize { inline: atom.inline, block: atom.block };
        let fragment = ctx.layout_child(id, &child_space, exclusions);
        atom.fragment = Some(fragment);
        if let Some(child) = ctx.fragments.get_mut(fragment) {
            child.border_rect.width = atom.size.width;
            child.border_rect.height = atom.size.height;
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
    let line_height = line_height(style, &s.items, &s.parts_pool);
    make_plans(
        PlanInput {
            items: &s.items,
            parts_pool: &s.parts_pool,
            space,
            exclusions,
            inline,
            block_origin: edges.logical.block_start,
            indent,
            height: line_height,
            wrap: style.white_space.allows_wrap(),
        },
        &mut s.plans,
    );
    clamp(&mut s.plans, style.line_clamp);
    let content_block = s.plans.iter().filter(|p| p.visible).map(|p| p.block + line_height).fold(0.0, f32::max).max(root_block_size(style, space, pb_block, mode));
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
    let fragment = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node_id, rect)
            .padding(edges.padding)
            .border(edges.border)
            .margin(edges.margin)
            .scroll_overflow(scroll)
            .baselines(first_baseline, last_baseline)
            .z_index(style.z_index)
            .stacking_context(style.z_index.is_some() || style.opacity < 1.0 || style.has_transform || style.has_backdrop_filter)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !oof(style))
            .clips_overflow(style.overflow_x != crate::style_extract::OverflowMode::Visible || style.overflow_y != crate::style_extract::OverflowMode::Visible)
            .payload(payload),
    );
    for &child in &s.children { ctx.fragments.append_child(fragment, child); }
    let cb = ctx.fragments.get(fragment).map_or(rect, |f| f.padding_rect(ctx.fragments));
    for &(id, mut pos, fixed) in &s.oofs {
        pos.inline_cb_rect = Some(cb);
        ctx.oof_candidates.push(OofCandidate { box_id: id, static_pos: pos, is_fixed: fixed });
    }
    ctx.inline_scratch = Some(s);
    fragment
}
fn collect(ctx: &LayoutCtx<'_>, root: BoxId, space: &ConstraintSpace, s: &mut InlineScratch) {
    if let (Some(root_box), Some(doc)) = (ctx.boxes.get(root), ctx.doc) {
        if root_box.is_inline_dom_direct() {
            if let Some(root_node) = root_box.node_id {
                let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
                collect_direct_dom(ctx, doc, root_node, root_box.style_id, basis, s);
                return;
            }
        }
    }
    s.child_buf.clear();
    s.child_buf.extend(ctx.boxes.children(root));
    for &id in s.child_buf.iter().rev() { s.visit_stack.push(Visit::Enter(id)); }
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let (mut seen, mut prior_space) = (false, false);
    while let Some(visit) = s.visit_stack.pop() {
        let id = match visit {
            Visit::Exit(edge) => { s.raw.push(Raw::Edge(edge, false)); continue; }
            Visit::Enter(id) => id,
        };
        let Some(node) = ctx.boxes.get(id) else { continue };
        let node_style = ctx.boxes.style_by_id(node.style_id);
        if oof(node_style) { s.raw.push(Raw::Oof(id, node_style.position == PositionKind::Fixed)); continue; }
        match node.kind {
            BoxKind::Text => {
                push_collapsed_text(s, ctx.box_text(id), node.node_id, node.style_id, node_style, &mut seen, &mut prior_space);
            }
            BoxKind::Inline => {
                if node_style.has_inline_edges {
                    let wrap = node_style.white_space.allows_wrap();
                    let start = inline_edge(node.node_id, node_style, basis, true, wrap);
                    let end = inline_edge(node.node_id, node_style, basis, false, wrap);
                    s.raw.push(Raw::Edge(start, true));
                    s.visit_stack.push(Visit::Exit(end));
                }
                s.child_buf.clear();
                s.child_buf.extend(ctx.boxes.children(id));
                for &cid in s.child_buf.iter().rev() { s.visit_stack.push(Visit::Enter(cid)); }
            }
            BoxKind::InlineBlock | BoxKind::Replaced => s.raw.push(Raw::Atomic(id)),
            _ => {}
        }
    }
    prune(ctx.boxes, s);
}

fn push_collapsed_text(
    s: &mut InlineScratch,
    raw_text: &str,
    node_id: Option<NodeId>,
    style_id: StyleId,
    node_style: &BoxStyle,
    seen: &mut bool,
    prior_space: &mut bool,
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
    s: &mut InlineScratch,
) {
    push_dom_children_rev(doc, root_node, root_style, s);
    let (mut seen, mut prior_space) = (false, false);
    while let Some(visit) = s.dom_stack.pop() {
        let (nid, parent_style) = match visit {
            DomVisit::Exit(edge) => { s.raw.push(Raw::Edge(edge, false)); continue; }
            DomVisit::Enter(nid, st) => (nid, st),
        };
        let Some(links) = doc.links(nid) else { continue };
        match links.kind {
            NodeKind::Text => {
                if let Some(raw_text) = doc.text(nid) {
                    let st = ctx.boxes.style_by_id(parent_style);
                    push_collapsed_text(s, raw_text, Some(nid), parent_style, st, &mut seen, &mut prior_space);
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
                if st.has_inline_edges {
                    let wrap = st.white_space.allows_wrap();
                    let start = inline_edge(Some(nid), st, basis, true, wrap);
                    let end = inline_edge(Some(nid), st, basis, false, wrap);
                    if start.width != 0.0 || end.width != 0.0 {
                        s.raw.push(Raw::Edge(start, true));
                        s.dom_stack.push(DomVisit::Exit(end));
                    }
                }
                push_dom_children_rev(doc, nid, sid, s);
            }
            _ => {}
        }
    }
    prune(ctx.boxes, s);
}

fn push_dom_children_rev(doc: &wave_dom::Document, parent: NodeId, style: StyleId, s: &mut InlineScratch) {
    s.dom_child_buf.clear();
    for_each_flat_child(doc, parent, |child| s.dom_child_buf.push(child));
    for &cid in s.dom_child_buf.iter().rev() {
        s.dom_stack.push(DomVisit::Enter(cid, style));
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
                if !has { s.keep_buf[start] = false; s.keep_buf[i] = false; }
                else if let Some(parent) = s.prune_stack.last_mut() { parent.1 = true; }
            },
            Raw::Text(t) => {
                let slice = &s.collapsed_buf[t.start as usize..(t.start + t.len) as usize];
                if content(slice, boxes.style_by_id(t.style_id).white_space) {
                    if let Some(parent) = s.prune_stack.last_mut() { parent.1 = true; }
                }
            }
            Raw::Atomic(_) => if let Some(parent) = s.prune_stack.last_mut() { parent.1 = true; },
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
fn shape_items(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, advance_only: bool) {
    let boxes = ctx.boxes;
    let fonts = &ctx.text.fonts;
    s.ascii_font_cache.sync(fonts);
    let shaper = &mut ctx.text.shaper;
    for ri in 0..s.raw.len() {
        match s.raw[ri] {
            Raw::Text(text) => {
                let style = boxes.style_by_id(text.style_id);
                shape_text(text, style, fonts, shaper, s, advance_only);
            }
            Raw::Edge(edge, _) => s.items.push(Item::Edge(edge)),
            Raw::Atomic(id) => s.items.push(Item::Pending(id)),
            Raw::Oof(id, fixed) => s.items.push(Item::Oof(id, fixed)),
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
) {
    let source_start = text.start as usize;
    let source_end = source_start + text.len as usize;
    let source = &s.collapsed_buf[source_start..source_end];
    let font_generation = s.ascii_font_cache.generation;
    let is_vertical = style.writing_mode.is_vertical();
    let ascii_font = if s.ascii_font_cache.len > 0 && text.is_ascii {
        let first_ch = source.as_bytes().first().map(|&b| b as char);
        let font = s.ascii_font_cache.resolve(fonts, first_ch);
        let fid = font.map_or(0, FontId::index);
        let (bytes, face) = font.and_then(|id| fonts.font_data(id)).unwrap_or((&[], 0));
        Some((fid, bytes, face))
    } else {
        None
    };
    resolve_bidi_runs_known_ascii(source, style.direction == Direction::Rtl, text.is_ascii, &mut s.bidi);
    line_break_opportunities_known_ascii(source, text.is_ascii, &mut s.breaks);
    let final_mandatory = source.as_bytes().last().is_some_and(|&b| b == b'\n')
        || (!text.is_ascii && source.chars().next_back().is_some_and(mandatory_char));
    s.breaks.push(BreakOpportunity {
        byte_offset: u32::try_from(source.len()).unwrap_or(u32::MAX),
        mandatory: final_mandatory,
    });
    let mut start = 0usize;
    let mut bidi_idx = 0usize;
    let single_level = if s.bidi.len() == 1 { Some(s.bidi[0].level) } else { None };
    let break_count = s.breaks.len();
    for bi in 0..break_count {
        let br = s.breaks[bi];
        let end = usize::try_from(br.byte_offset).unwrap_or(source.len());
        if end < start || end > source.len() { continue; }
        let mut visible_end = end;
        if br.mandatory {
            visible_end = source[..end].char_indices().next_back().map_or(end, |(offset, _)| offset);
        }
        let trim = if style.white_space.collapses_spaces() {
            trim_end_ws_len(&source[..visible_end])
        } else {
            visible_end
        };
        let part_start = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
        let mut trailing = 0.0;
        if let Some(level) = single_level {
            if start < visible_end {
                let mut input = ShapeInput {
                    source,
                    node_id: text.node_id,
                    style,
                    level,
                    trim,
                    fonts,
                    font_generation,
                    is_vertical,
                    ascii_font,
                    shaper: &mut *shaper,
                    out: &mut s.shaped,
                    parts_pool: &mut s.parts_pool,
                    trailing: &mut trailing,
                    advance_only,
                };
                shape_range(&mut input, start, visible_end);
            }
        } else {
            while bidi_idx < s.bidi.len() && usize::try_from(s.bidi[bidi_idx].end).unwrap_or(source.len()) <= start {
                bidi_idx += 1;
            }
            let mut cur = bidi_idx;
            while cur < s.bidi.len() {
                let run = s.bidi[cur];
                let run_start = usize::try_from(run.start).unwrap_or(0);
                if run_start >= visible_end { break; }
                let a = run_start.max(start);
                let b = usize::try_from(run.end).unwrap_or(source.len()).min(visible_end);
                if a < b {
                    let mut input = ShapeInput {
                        source,
                        node_id: text.node_id,
                        style,
                        level: run.level,
                        trim,
                        fonts,
                        font_generation,
                        is_vertical,
                        ascii_font,
                        shaper: &mut *shaper,
                        out: &mut s.shaped,
                        parts_pool: &mut s.parts_pool,
                        trailing: &mut trailing,
                        advance_only,
                    };
                    shape_range(&mut input, a, b);
                }
                cur += 1;
            }
        }
        let part_len = u16::try_from(s.parts_pool.len() - part_start as usize).unwrap_or(u16::MAX);
        if visible_end > start || br.mandatory {
            let visible = if style.white_space.collapses_spaces() {
                trim > start
            } else {
                content(&source[start..visible_end], style.white_space)
            };
            s.items.push(Item::Text(TextAtom {
                part_start,
                part_len,
                trailing_width: trailing,
                visible,
                break_after: style.white_space.allows_wrap() && !br.mandatory,
                mandatory: br.mandatory,
            }));
        }
        start = end;
    }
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
    let (font_id, bytes, face) = if let Some((fid, bytes, face)) = input.ascii_font {
        (fid, bytes, face)
    } else if input.fonts.is_empty() {
        (0, &[][..], 0)
    } else {
        let font = input.fonts.resolve(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, value.chars().next());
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
    };
    if input.advance_only {
        let trim_local = if tab.is_none() && input.trim < end {
            input.trim.saturating_sub(start)
        } else {
            value.len()
        };
        let known_single_word =
            input.ascii_font.is_some() && tab.is_none() && style.white_space.collapses_spaces();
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
    });
}
fn atomic_dimensions(ctx: &mut LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace, parent_mode: WritingMode) -> Atomic {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(id) else { return Atomic { fragment: None, size: PhysicalSize::default(), padding: PhysicalEdges::default(), border: PhysicalEdges::default(), margin: PhysicalEdges::default(), inline: 0.0, block: 0.0, margin_start: 0.0, margin_end: 0.0, level: 0 } };
    let (style, meta, kind) = (boxes.style_by_id(node.style_id), *boxes.meta_of(node), node.kind);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let size = if kind == BoxKind::Replaced {
        crate::fc::replaced_oof::resolve_replaced_size(style, &meta, space)
    } else {
        let intrinsic = measure_inline(ctx, id, space);
        let mode = style.writing_mode;
        let logical = phys_extent(padding, border, mode, style.direction);
        let (pi, pb) = (logical.inline_start + logical.inline_end, logical.block_start + logical.block_end);
        let inline = axis_size(if mode.is_vertical() { style.height } else { style.width }, if mode.is_vertical() { style.min_height } else { style.min_width }, if mode.is_vertical() { style.max_height } else { style.max_width }, Some(basis), pi, style.box_sizing, intrinsic.max_content);
        let block_basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
        let block = axis_size(if mode.is_vertical() { style.width } else { style.height }, if mode.is_vertical() { style.min_width } else { style.min_height }, if mode.is_vertical() { style.max_width } else { style.max_height }, block_basis, pb, style.box_sizing, style.line_height.unwrap_or(style.font_size));
        LogicalSize { inline: inline + pi, block: block + pb }.to_physical(mode)
    };
    let logical = size.to_logical(parent_mode);
    let margin_logical = margin.to_logical(parent_mode, style.direction);
    Atomic { fragment: None, size, padding, border, margin, inline: logical.inline, block: logical.block, margin_start: margin_logical.inline_start, margin_end: margin_logical.inline_end, level: u8::from(style.direction == Direction::Rtl) }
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
fn make_plans(input: PlanInput<'_>, plans: &mut Vec<Plan>) {
    let PlanInput { items, parts_pool, space, exclusions, inline, block_origin, indent, height, wrap } = input;
    plans.clear();
    let (mut index, mut block, mut count) = (0usize, 0.0f32, 0usize);
    while index < items.len() {
        let step = height.max(FIT_SLACK);
        let at = space.fragmentainer_offset + block_origin + block;
        let band = exclusions.available_band(at, step, inline);
        if band.1 - band.0 <= FIT_SLACK {
            let (next, _, _) = exclusions.find_band_for_box(at, FIT_SLACK, step, inline);
            if next > at + FIT_SLACK { block += next - at; continue; }
        }
        let (start, mut used, mut tail) = (index, 0.0f32, 0.0f32);
        let (mut shown, mut wrapped, mut forced) = (false, false, false);
        let first_indent = if count == 0 { indent } else { 0.0 };
        while index < items.len() {
            let item = &items[index];
            let width = item.width(first_indent + used, parts_pool);
            let over = used - tail + width > band.1 - band.0 - first_indent + FIT_SLACK;
            if shown && index > start && items[index - 1].break_after(wrap) && over { wrapped = true; break; }
            used += width;
            tail = item.trailing();
            shown |= item.visible();
            index += 1;
            if item.mandatory() { forced = true; break; }
        }
        let visible = shown || forced;
        plans.push(Plan { start, end: index, block, band, indent: first_indent, used, trailing: tail, visible, wrapped, mandatory: forced, truncated: false });
        if visible { count += 1; block += step; }
    }
    if plans.last().is_some_and(|plan| plan.mandatory) {
        let step = height.max(FIT_SLACK);
        let at = space.fragmentainer_offset + block_origin + block;
        plans.push(Plan { start: items.len(), end: items.len(), block, band: exclusions.available_band(at, step, inline), indent: 0.0, used: 0.0, trailing: 0.0, visible: true, wrapped: false, mandatory: false, truncated: false });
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
    let has_atomic_or_oof = s.items[plan.start..plan.end]
        .iter()
        .any(|i| matches!(i, Item::Atomic(_) | Item::Oof(_, _)));
    let (item_start, item_len) = if retain_lines || has_atomic_or_oof {
        emit_line_items(ctx, s, input, origin, block, has_atomic_or_oof, scroll)
    } else {
        (0, 0)
    };
    if !plan.visible { return None; }
    let rect = logical_rect(edges.logical.inline_start + plan.band.0, block, plan.band.1 - plan.band.0, height, container, style.writing_mode, style.direction);
    let (ascent, descent) = metrics(ctx, &s.items, &s.parts_pool, plan, style, height, quirks);
    Some(LineBox { rect, baseline: ascent, ascent, descent, item_start, item_len, truncated_by_line_clamp: plan.truncated })
}

fn emit_line_items(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    input: LineRenderInput<'_>,
    origin: f32,
    block: f32,
    has_atomic_or_oof: bool,
    scroll: &mut PhysicalSize,
) -> (u32, u32) {
    let LineRenderInput { plan, style, edges, container, height, retain_lines, .. } = input;
    s.line_items.clear();
    build_visuals(&s.items, &s.parts_pool, plan, style.text_align, &mut s.extras, &mut s.visuals);
    s.levels.clear();
    s.levels.extend(s.visuals.iter().map(|e| e.level));
    visual_reorder_levels_into(&s.levels, &mut s.order);
    let mut cursor = origin;
    let mut previous_extra = 0.0f32;
    for oi in 0..s.order.len() {
        let entry = s.visuals[s.order[oi]];
        match entry.item {
            Visual::Text(item, part_idx) if retain_lines => {
                emit_text_visual(ctx, s, item, part_idx, entry, cursor, block, height, container, style, entry.extra == 0.0 && previous_extra == 0.0);
            }
            Visual::Edge(item) if retain_lines => {
                if let Some(Item::Edge(edge)) = s.items.get(item) {
                    let rect = logical_rect(cursor + edge.margin, block, (entry.width - edge.margin).max(0.0), height, container, style.writing_mode, style.direction);
                    s.line_items.push(LineItem::InlineBoxDecoration { node_id: edge.node_id, rect, margin_offset_x: edge.margin, opacity: edge.opacity });
                }
            }
            Visual::Atomic(item) => {
                emit_atomic_visual(ctx, s, item, cursor, block, container, style, retain_lines, scroll);
            }
            _ => {}
        }
        previous_extra = entry.extra;
        cursor += entry.width;
    }
    if has_atomic_or_oof {
        collect_line_oofs(s, plan, origin, block, edges);
    }
    if retain_lines { ctx.fragments.push_line_items(&s.line_items) } else { (0, 0) }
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
    height: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    allow_merge: bool,
) {
    let Some(Item::Text(atom)) = s.items.get(item) else { return };
    let part = atom.parts(&s.parts_pool)[part_idx];
    let start = usize::try_from(part.run.glyph_start).unwrap_or(0);
    let end = start.saturating_add(part.run.glyph_len as usize);
    let src = s.shaped.glyphs.get(start..end).unwrap_or(&[]);
    let needs_mut = part.tab.is_some()
        || (entry.trim_trailing && part.trailing_len > 0)
        || (entry.extra > 0.0 && part.trailing_len > 0);
    let (glyph_start, glyph_len) = if !needs_mut {
        ctx.fragments.push_shaped_glyphs(src, part.run.is_vertical)
    } else {
        s.glyph_tmp.clear();
        s.glyph_tmp.extend_from_slice(src);
        if part.tab.is_some() { set_tab_advance(&mut s.glyph_tmp, entry.width, part.run.is_vertical); }
        if entry.trim_trailing && part.trailing_len > 0 { trim_glyphs(&mut s.glyph_tmp, part.trailing_start, part.trailing_len, part.run.is_vertical); }
        if entry.extra > 0.0 && part.trailing_len > 0 { justify_glyphs(&mut s.glyph_tmp, part.trailing_start, part.trailing_len, entry.extra, part.run.is_vertical); }
        ctx.fragments.push_shaped_glyphs(&s.glyph_tmp, part.run.is_vertical)
    };
    let rect = logical_rect(cursor, block, entry.width, height, container, style.writing_mode, style.direction);
    if !(allow_merge && coalesce_text_run(&mut s.line_items, part, glyph_start, glyph_len, rect, entry.width)) {
        s.line_items.push(LineItem::TextRun { node_id: part.node_id, font_id: part.run.font_id, font_size_px: part.run.font_size_px, glyph_start, glyph_len, source_start: part.run.source_start, source_end: part.run.source_end, x: rect.x, y: rect.y, width: entry.width, is_rtl: part.run.is_rtl, is_vertical: part.run.is_vertical });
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
    let rect = logical_rect(cursor + atom.margin_start, block, atom.inline, atom.block, container, style.writing_mode, style.direction);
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
            Some(Item::Text(text)) => for (part_index, part) in text.parts(pool).iter().enumerate() {
                let trim_trailing = i + 1 == plan.end && plan.trailing > 0.0 && part.trailing_width > 0.0;
                let trimmed = if trim_trailing { part.trailing_width } else { 0.0 };
                let extra = if !do_justify || part.trailing_len == 0 || trim_trailing { 0.0 } else { extras[i - plan.start] };
                let width = (part.width(logical) - trimmed).max(0.0) + extra;
                out.push(VisualItem { level: part.level, width, extra, trim_trailing, item: Visual::Text(i, part_index) });
                logical += width;
            },
            Some(Item::Edge(edge)) => { out.push(VisualItem { level: edge.level, width: edge.width, extra: 0.0, trim_trailing: false, item: Visual::Edge(i) }); logical += edge.width; }
            Some(Item::Atomic(atom)) => { let width = atom.inline + atom.margin_start + atom.margin_end; out.push(VisualItem { level: atom.level, width, extra: 0.0, trim_trailing: false, item: Visual::Atomic(i) }); logical += width; }
            _ => {}
        }
    }
}
fn metrics(ctx: &LayoutCtx<'_>, items: &[Item], pool: &[Part], plan: Plan, style: &BoxStyle, height: f32, quirks: bool) -> (f32, f32) {
    let root = wave_text::fonts::FontRegistry::fallback_metrics(style.font_size);
    let (mut ascent, mut descent) = if quirks { (0.0, 0.0) } else { (root.ascent, root.descent) };
    let empty_fonts = ctx.text.fonts.is_empty();
    for item in items.get(plan.start..plan.end).unwrap_or(&[]) {
        let Item::Text(text) = item else { continue };
        for part in text.parts(pool) {
            let m = if empty_fonts {
                wave_text::fonts::FontRegistry::fallback_metrics(part.run.font_size_px)
            } else {
                FontId::from_index(part.run.font_id)
                    .and_then(|id| ctx.text.fonts.metrics(id, part.run.font_size_px))
                    .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(part.run.font_size_px))
            };
            ascent = ascent.max(m.ascent);
            descent = descent.max(m.descent);
        }
    }
    if plan.start == plan.end && quirks { return (0.0, 0.0); }
    let lead = (height - ascent - descent).max(0.0) * 0.5;
    (ascent + lead, descent + lead)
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
fn line_height(style: &BoxStyle, items: &[Item], pool: &[Part]) -> f32 {
    let mut height = style.line_height.unwrap_or(style.font_size).max(0.0);
    for item in items {
        match item {
            Item::Text(text) => for part in text.parts(pool) { height = height.max(part.run.font_size_px); },
            Item::Atomic(atom) => height = height.max(atom.block),
            _ => {}
        }
    }
    height
}
fn root_inline_size(style: &BoxStyle, space: &ConstraintSpace, available: f32, pb: f32, margin: LogicalEdges) -> f32 {
    let vertical = style.writing_mode.is_vertical();
    let (value, min, max) = if vertical { (style.height, style.min_height, style.max_height) } else { (style.width, style.min_width, style.max_width) };
    let basis = space.pct_inline.unwrap_or(space.available.inline);
    let resolve = |value: LengthPctAuto| value.resolve(Some(basis)).filter(|v| v.is_finite()).map(|v| if style.box_sizing == crate::style_extract::BoxSizing::BorderBox { (v - pb).max(0.0) } else { v.max(0.0) });
    let min = resolve(min).unwrap_or(0.0);
    let max = resolve(max).unwrap_or(f32::INFINITY).max(min);
    resolve(value).unwrap_or((available - margin.inline_start - margin.inline_end - pb).max(0.0)).max(min).min(max)
}
fn root_block_size(style: &BoxStyle, space: &ConstraintSpace, pb: f32, mode: WritingMode) -> f32 {
    let value = if mode.is_vertical() { style.width } else { style.height };
    let basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    value.resolve(basis).filter(|v| v.is_finite()).map(|v| if style.box_sizing == crate::style_extract::BoxSizing::BorderBox { (v - pb).max(0.0) } else { v.max(0.0) }).unwrap_or(0.0)
}
fn edges(style: &BoxStyle, basis: f32, mode: WritingMode, direction: Direction) -> Edges {
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let p = padding.to_logical(mode, direction);
    let b = border.to_logical(mode, direction);
    Edges { padding, border, margin, logical: LogicalEdges { inline_start: p.inline_start + b.inline_start, inline_end: p.inline_end + b.inline_end, block_start: p.block_start + b.block_start, block_end: p.block_end + b.block_end }, border_logical: b, margin_logical: margin.to_logical(mode, direction) }
}
fn inline_edge(node_id: Option<NodeId>, s: &BoxStyle, basis: f32, start: bool, wrap: bool) -> Edge {
    let p = padding(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let b = phys(s.border).to_logical(s.writing_mode, s.direction);
    let m = margins(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let (width, margin) = if start { (p.inline_start + b.inline_start + m.inline_start, m.inline_start) } else { (p.inline_end + b.inline_end + m.inline_end, m.inline_end) };
    Edge { node_id, width, margin, opacity: s.opacity, level: u8::from(s.direction == Direction::Rtl), break_after: !start && wrap }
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
    use crate::style_extract::LengthPct;
    use wave_text::bidi_segment::WhiteSpaceMode;
    use wave_text::TextContext;
    fn root(tree: &mut BoxTree, style: BoxStyle) -> BoxId { let id = tree.alloc_box_with_style(BoxKind::Block, None, style); tree.set_root(id); id }
    fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) { let sid = tree.push_style(style); let id = tree.alloc_synthetic_text(value.into(), sid); tree.append_child(parent, id); }
    fn run(tree: &BoxTree, root: BoxId, width: f32, ex: &mut ExclusionSpace) -> (FragmentTree, FragmentId) {
        let (mut tx, mut frags, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(width, 300.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let id = { let mut ctx = LayoutCtx::new(None, tree, &mut tx, &mut frags, &mut cache); layout_inline(&mut ctx, root, &space, ex) }; (frags, id)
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
        let Some(bytes) = real_font_bytes("Arimo.ttf") else { return };
        let empty_registry = wave_text::fonts::FontRegistry::new();
        let mut empty_cache = AsciiFontCache::default();
        empty_cache.sync(&empty_registry);
        assert_eq!(empty_cache.resolve(&empty_registry, Some('a')), empty_registry.resolve(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, Some('a')));
        let mut single = wave_text::fonts::FontRegistry::new();
        single.register_font_bytes(bytes.clone(), Some("Only"), Vec::new()).expect("font registers");
        single.set_generic_family(GenericFamily::SansSerif, "Only");
        let mut single_cache = AsciiFontCache::default();
        single_cache.sync(&single);
        for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
            assert_eq!(single_cache.resolve(&single, Some(ch)), single.resolve(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, Some(ch)), "single char={ch:?}");
        }
        let mut multi = wave_text::fonts::FontRegistry::new();
        multi.register_font_bytes(bytes.clone(), Some("Sans"), vec![wave_text::fonts::UnicodeRange { start: 0x61, end: 0x61 }]).expect("font registers");
        multi.register_font_bytes(bytes, Some("Sans"), vec![wave_text::fonts::UnicodeRange { start: 0x62, end: 0x62 }]).expect("font registers");
        multi.set_generic_family(GenericFamily::SansSerif, "Sans");
        let mut cache = AsciiFontCache::default();
        cache.sync(&multi);
        for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
            let direct = multi.resolve(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, Some(ch));
            assert_eq!(cache.resolve(&multi, Some(ch)), direct, "multi char={ch:?}");
        }
        assert_eq!(cache.resolve(&multi, Some('a')).map(FontId::index), Some(0));
        assert_eq!(cache.resolve(&multi, Some('b')).map(FontId::index), Some(1));
        assert_eq!(cache.resolve(&multi, Some(' ')).map(FontId::index), Some(0));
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
}
}
pub use inner::{layout_inline, measure_inline, InlineScratch};
