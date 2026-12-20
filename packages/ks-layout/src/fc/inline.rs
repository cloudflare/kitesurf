// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline formatting, intrinsic sizing, line breaking, and glyph placement.
#[rustfmt::skip]
mod inner {
use ks_text::bidi_segment::{collapse_whitespace, line_break_opportunities, next_tab_stop, resolve_bidi_runs, visual_reorder_levels, CollapsedText};
use ks_text::fonts::{FontId, FontStyle, GenericFamily};
use ks_text::shape::{ShapedBuffer, ShapedGlyph, ShapedRun, ShapeRunParams};
use crate::box_tree::{BoxKind, BoxNode};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition};
use crate::fc::LayoutCtx;
use crate::fragment::{Fragment, FragmentPayload, LineBox, LineItem};
use crate::geometry::{Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, FloatSide, LengthPctAuto, PositionKind, TextAlign};
use crate::{BoxId, FragmentId};
const FIT_SLACK: f32 = 1e-3;
type NodeId = ks_dom::NodeId;
#[derive(Clone)]
struct Edge {
    node_id: Option<NodeId>,
    width: f32,
    margin: f32,
    opacity: f32,
    level: u8,
    break_after: bool,
}
struct RawText { node_id: Option<NodeId>, text: CollapsedText, style: BoxStyle }
enum Raw { Text(Box<RawText>), Edge(Edge, bool), Atomic(BoxId), Oof(BoxId, bool) }
enum Visit { Enter(BoxId), Exit(Edge) }
struct Tab { space: f32, size: f32, length: bool }
struct Part { run: ShapedRun, node_id: Option<NodeId>, level: u8, tab: Option<Tab>, trailing: Vec<u32>, trailing_width: f32 }
struct TextAtom { parts: Vec<Part>, trailing_width: f32, visible: bool, break_after: bool, mandatory: bool }
struct Atomic { fragment: Option<FragmentId>, size: PhysicalSize, padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, inline: f32, block: f32, margin_start: f32, margin_end: f32, level: u8 }
enum Item { Text(TextAtom), Edge(Edge), Pending(BoxId), Atomic(Atomic), Oof(BoxId, bool) }

impl Part {
    fn width(&self, x: f32) -> f32 {
        self.tab.as_ref().map_or(self.run.advance, |tab| (next_tab_stop(x, tab.space, tab.size, tab.length) - x).max(0.0))
    }
}
impl TextAtom {
    fn width(&self, x: f32) -> f32 {
        let mut cursor = x;
        for part in &self.parts { cursor += part.width(cursor); }
        cursor - x
    }
}
impl Item {
    fn width(&self, x: f32) -> f32 {
        match self {
            Self::Text(text) => text.width(x),
            Self::Edge(edge) => edge.width,
            Self::Atomic(atomic) => atomic.inline + atomic.margin_start + atomic.margin_end,
            Self::Pending(_) | Self::Oof(_, _) => 0.0,
        }
    }
    fn trailing(&self) -> f32 { if let Self::Text(text) = self { text.trailing_width } else { 0.0 } }
    fn visible(&self) -> bool {
        match self { Self::Text(text) => text.visible, Self::Edge(edge) => edge.width != 0.0, Self::Atomic(_) | Self::Pending(_) => true, Self::Oof(_, _) => false }
    }
    fn break_after(&self, wrap: bool) -> bool {
        match self { Self::Text(text) => text.break_after, Self::Edge(edge) => edge.break_after, Self::Atomic(_) | Self::Pending(_) | Self::Oof(_, _) => wrap }
    }
    fn mandatory(&self) -> bool { matches!(self, Self::Text(TextAtom { mandatory: true, .. })) }
}
#[derive(Clone, Copy)]
struct Edges { padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, logical: LogicalEdges, border_logical: LogicalEdges, margin_logical: LogicalEdges }
#[derive(Clone, Copy)]
struct Plan { start: usize, end: usize, block: f32, band: (f32, f32), indent: f32, used: f32, trailing: f32, visible: bool, wrapped: bool, mandatory: bool, truncated: bool }
#[derive(Clone, Copy)]
enum Visual { Text(usize, usize), Edge(usize), Atomic(usize) }
struct VisualItem { level: u8, width: f32, extra: f32, trim_trailing: bool, item: Visual }
struct ShapeInput<'a> {
    text: &'a RawText,
    level: u8,
    trim: usize,
    fonts: &'a ks_text::fonts::FontRegistry,
    shaper: &'a mut ks_text::shape::Shaper,
    out: &'a mut ShapedBuffer,
    parts: &'a mut Vec<Part>,
    trailing: &'a mut f32,
}
struct PlanInput<'a> {
    items: &'a [Item],
    space: &'a ConstraintSpace,
    exclusions: &'a ExclusionSpace,
    inline: f32,
    block_origin: f32,
    indent: f32,
    height: f32,
    wrap: bool,
}
struct LineRenderInput<'a> {
    items: &'a [Item],
    shaped: &'a ShapedBuffer,
    plan: Plan,
    style: &'a BoxStyle,
    edges: Edges,
    container: PhysicalSize,
    height: f32,
    quirks: bool,
}

/// Measure an inline formatting context's min-content and max-content sizes.
pub fn measure_inline(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let Some(style) = ctx.boxes.get(box_id).map(|node| node.style.clone()) else { return IntrinsicSizes::default() };
    let raw = collect(ctx, box_id, space);
    let (mut items, _) = shape_items(ctx, raw);
    for item in &mut items {
        let Item::Pending(id) = item else { continue };
        *item = Item::Atomic(atomic_dimensions(ctx, *id, space, style.writing_mode));
    }
    measure_items(&items, style.text_indent.resolve_or_zero(space.pct_inline), style.white_space.allows_wrap())
}
/// Lay out an inline formatting context into line fragments.
pub fn layout_inline(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, exclusions: &mut ExclusionSpace) -> FragmentId {
    let Some(root) = ctx.boxes.get(box_id) else { return ctx.layout_child(box_id, space, exclusions) };
    let (style, node_id) = (root.style.clone(), root.node_id);
    let mode = style.writing_mode;
    let direction = style.direction;
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let edges = edges(&style, basis, mode, direction);
    let (pb_inline, pb_block) = extents(edges.logical);
    let available = space.fixed_inline.unwrap_or(space.available.inline).max(0.0);
    let inline = root_inline_size(&style, space, available, pb_inline, edges.margin_logical);
    let border_inline = inline + pb_inline;
    let raw = collect(ctx, box_id, space);
    let (mut items, shaped) = shape_items(ctx, raw);
    for item in &mut items {
        let Item::Pending(id) = item else { continue };
        let mut atom = atomic_dimensions(ctx, *id, space, mode);
        let mut child_space = space.clone();
        child_space.fixed_inline = Some(atom.inline);
        child_space.fixed_block = Some(atom.block);
        child_space.available = LogicalSize { inline: atom.inline, block: atom.block };
        let fragment = ctx.layout_child(*id, &child_space, exclusions);
        atom.fragment = Some(fragment);
        if let Some(child) = ctx.fragments.get_mut(fragment) {
            child.border_rect.width = atom.size.width;
            child.border_rect.height = atom.size.height;
            child.padding = atom.padding;
            child.border = atom.border;
            child.margin = atom.margin;
        }
        *item = Item::Atomic(atom);
    }
    let indent = style.text_indent.resolve_or_zero(Some(inline));
    let line_height = line_height(&style, &items);
    let mut plans = make_plans(PlanInput {
        items: &items,
        space,
        exclusions,
        inline,
        block_origin: edges.logical.block_start,
        indent,
        height: line_height,
        wrap: style.white_space.allows_wrap(),
    });
    clamp(&mut plans, style.line_clamp);
    let content_block = plans.iter().filter(|p| p.visible).map(|p| p.block + line_height).fold(0.0, f32::max).max(root_block_size(&style, space, pb_block, mode));
    let size = LogicalSize { inline: border_inline, block: content_block + pb_block }.to_physical(mode);
    let container = PhysicalSize { width: size.width, height: size.height };
    let mut lines = Vec::new();
    let mut children = Vec::new();
    let mut oofs: Vec<(BoxId, OofStaticPosition, bool)> = Vec::new();
    let mut scroll = container;
    for plan in plans {
        let line = render_line(
            ctx,
            LineRenderInput {
                items: &items,
                shaped: &shaped,
                plan,
                style: &style,
                edges,
                container,
                height: line_height,
                quirks: space.quirks_mode,
            },
            &mut oofs,
            &mut children,
            &mut scroll,
        );
        if let Some(line) = line { lines.push(line); }
    }
    let first_baseline = lines.first().map(|line| line.rect.y + line.baseline);
    let last_baseline = lines.last().map(|line| line.rect.y + line.baseline);
    let (start, len) = ctx.fragments.push_lines(lines);
    let rect = PhysicalRect { x: 0.0, y: 0.0, width: size.width, height: size.height };
    let fragment = ctx.fragments.alloc_fragment(Fragment {
        box_id, node_id, border_rect: rect, padding: edges.padding, border: edges.border, margin: edges.margin,
        ink_overflow: rect, scroll_overflow: scroll,
        first_baseline,
        last_baseline,
        first_child: None, last_child: None, next_sibling: None, parent: None, z_index: style.z_index,
        is_stacking_context: style.z_index.is_some() || style.opacity < 1.0 || style.has_transform || style.has_backdrop_filter,
        is_positioned: style.position != PositionKind::Static,
        is_float: matches!(style.float, FloatSide::Left | FloatSide::Right) && !oof(&style),
        clips_overflow: style.overflow_x != crate::style_extract::OverflowMode::Visible || style.overflow_y != crate::style_extract::OverflowMode::Visible,
        payload: FragmentPayload::LineRange { start, len },
    });
    for child in children { ctx.fragments.append_child(fragment, child); }
    let cb = ctx.fragments.get(fragment).map_or(rect, Fragment::padding_rect);
    for (id, mut pos, fixed) in oofs {
        pos.inline_cb_rect = Some(cb);
        ctx.oof_candidates.push(OofCandidate { box_id: id, static_pos: pos, is_fixed: fixed });
    }
    fragment
}
fn collect(ctx: &LayoutCtx<'_>, root: BoxId, space: &ConstraintSpace) -> Vec<Raw> {
    let mut raw = Vec::new();
    let mut stack = Vec::new();
    let mut children: Vec<BoxId> = ctx.boxes.children(root).collect();
    children.reverse();
    stack.extend(children.into_iter().map(Visit::Enter));
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let (mut seen, mut prior_space) = (false, false);
    while let Some(visit) = stack.pop() {
        let id = match visit {
            Visit::Exit(edge) => { raw.push(Raw::Edge(edge, false)); continue; }
            Visit::Enter(id) => id,
        };
        let Some(node) = ctx.boxes.get(id) else { continue };
        if oof(&node.style) { raw.push(Raw::Oof(id, node.style.position == PositionKind::Fixed)); continue; }
        match node.kind {
            BoxKind::Text => {
                let style = node.style.clone();
                let collapsed = collapse_whitespace(ctx.box_text(id), style.white_space, !seen || prior_space);
                prior_space = style.white_space.collapses_spaces() && collapsed.text.ends_with(' ');
                seen |= !collapsed.text.is_empty();
                if !collapsed.text.is_empty() && !collapsed.is_bidi_control_only {
                    raw.push(Raw::Text(Box::new(RawText { node_id: node.node_id, text: collapsed, style })));
                }
            }
            BoxKind::Inline => {
                let wrap = node.style.white_space.allows_wrap();
                let start = inline_edge(node, basis, true, wrap);
                let end = inline_edge(node, basis, false, wrap);
                raw.push(Raw::Edge(start, true));
                stack.push(Visit::Exit(end));
                let mut nested: Vec<BoxId> = ctx.boxes.children(id).collect();
                nested.reverse();
                stack.extend(nested.into_iter().map(Visit::Enter));
            }
            BoxKind::InlineBlock | BoxKind::Replaced => raw.push(Raw::Atomic(id)),
            _ => {}
        }
    }
    prune(raw)
}
fn prune(raw: Vec<Raw>) -> Vec<Raw> {
    let mut keep = vec![true; raw.len()];
    let mut stack: Vec<(usize, bool)> = Vec::new();
    for (i, item) in raw.iter().enumerate() {
        match item {
            Raw::Edge(_, true) => stack.push((i, false)),
            Raw::Edge(_, false) => if let Some((start, has)) = stack.pop() {
                if !has { keep[start] = false; keep[i] = false; }
                else if let Some(parent) = stack.last_mut() { parent.1 = true; }
            },
            Raw::Text(text) if content(&text.text.text, text.style.white_space) => if let Some(parent) = stack.last_mut() { parent.1 = true; },
            Raw::Atomic(_) => if let Some(parent) = stack.last_mut() { parent.1 = true; },
            _ => {}
        }
    }
    raw.into_iter().enumerate().filter_map(|(i, item)| keep[i].then_some(item)).collect()
}
fn shape_items(ctx: &mut LayoutCtx<'_>, raw: Vec<Raw>) -> (Vec<Item>, ShapedBuffer) {
    let mut items = Vec::new();
    let mut out = ShapedBuffer::default();
    let fonts = &ctx.text.fonts;
    let shaper = &mut ctx.text.shaper;
    for item in raw {
        match item {
            Raw::Text(text) => items.extend(shape_text(*text, fonts, shaper, &mut out)),
            Raw::Edge(edge, _) => items.push(Item::Edge(edge)),
            Raw::Atomic(id) => items.push(Item::Pending(id)),
            Raw::Oof(id, fixed) => items.push(Item::Oof(id, fixed)),
        }
    }
    (items, out)
}
fn shape_text(text: RawText, fonts: &ks_text::fonts::FontRegistry, shaper: &mut ks_text::shape::Shaper, out: &mut ShapedBuffer) -> Vec<Item> {
    let source = text.text.text.as_str();
    let bidi = resolve_bidi_runs(source, text.style.direction == Direction::Rtl);
    let mut breaks = line_break_opportunities(source);
    let final_mandatory = source.chars().next_back().is_some_and(mandatory_char);
    breaks.push(ks_text::bidi_segment::BreakOpportunity { byte_offset: u32::try_from(source.len()).unwrap_or(u32::MAX), mandatory: final_mandatory });
    let mut result = Vec::new();
    let mut start = 0usize;
    let mut bidi_idx = 0usize;
    for br in breaks {
        let end = usize::try_from(br.byte_offset).unwrap_or(source.len());
        if end < start || end > source.len() { continue; }
        let mut visible_end = end;
        if br.mandatory { visible_end = source[..end].char_indices().next_back().map_or(end, |(offset, _)| offset); }
        let trim = if text.style.white_space.collapses_spaces() { source[..visible_end].trim_end_matches(char::is_whitespace).len() } else { visible_end };
        let mut parts = Vec::new();
        let mut trailing = 0.0;
        while bidi_idx < bidi.len() && usize::try_from(bidi[bidi_idx].end).unwrap_or(source.len()) <= start {
            bidi_idx += 1;
        }
        let mut cur = bidi_idx;
        while cur < bidi.len() {
            let run = &bidi[cur];
            let run_start = usize::try_from(run.start).unwrap_or(0);
            if run_start >= visible_end { break; }
            let a = run_start.max(start);
            let b = usize::try_from(run.end).unwrap_or(source.len()).min(visible_end);
            if a < b {
                let mut input = ShapeInput {
                    text: &text,
                    level: run.level,
                    trim,
                    fonts,
                    shaper: &mut *shaper,
                    out: &mut *out,
                    parts: &mut parts,
                    trailing: &mut trailing,
                };
                shape_range(&mut input, a, b);
            }
            cur += 1;
        }
        if visible_end > start || br.mandatory {
            result.push(Item::Text(TextAtom { parts, trailing_width: trailing, visible: content(&source[start..visible_end], text.style.white_space), break_after: text.style.white_space.allows_wrap() && !br.mandatory, mandatory: br.mandatory }));
        }
        start = end;
    }
    result
}
fn shape_range(input: &mut ShapeInput<'_>, start: usize, end: usize) {
    let mut cursor = start;
    while cursor < end {
        let Some(rest) = input.text.text.text.get(cursor..end) else { break };
        if let Some(tab) = rest.find('\t') {
            let stop = cursor + tab;
            if stop > cursor {
                shape_piece(input, cursor, stop, None);
            }
            let count = input.parts.len();
            shape_piece(
                input,
                stop,
                stop + 1,
                Some(Tab {
                    space: 0.0,
                    size: input.text.style.tab_size,
                    length: input.text.style.tab_size_is_length,
                }),
            );
            if input.parts.len() > count {
                set_tab_space(input.parts, count);
            }
            cursor = stop + 1;
        } else {
            shape_piece(input, cursor, end, None);
            break;
        }
    }
}
fn set_tab_space(parts: &mut [Part], index: usize) { if let Some(part) = parts.get_mut(index) { if let Some(tab) = part.tab.as_mut() { tab.space = part.run.advance; } } }
fn shape_piece(input: &mut ShapeInput<'_>, start: usize, end: usize, tab: Option<Tab>) {
    let text = input.text;
    let level = input.level;
    let value = if tab.is_some() { " " } else { &text.text.text[start..end] };
    let Some(offset) = u32::try_from(start).ok() else { return };
    let font = input.fonts.resolve(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, value.chars().next());
    let font_id = font.map_or(0, FontId::index);
    let data = font.and_then(|id| input.fonts.font_data(id));
    let (bytes, face) = data.unwrap_or((&[], 0));
    let run_index = input.out.runs.len();
    let glyph_start = input.out.glyphs.len();
    input.shaper.shape_run(ShapeRunParams { font_id, font_generation: input.fonts.generation(), font_bytes: bytes, face_index: face, font_size_px: text.style.font_size, text: value, source_offset: offset, is_rtl: level & 1 == 1, is_vertical: text.style.writing_mode.is_vertical(), letter_spacing: text.style.letter_spacing, word_spacing: text.style.word_spacing }, input.out);
    let Some(mut run) = input.out.runs.get(run_index).copied() else { return };
    let mut trailing_glyphs = Vec::new();
    let mut trailing_width = 0.0;
    for i in glyph_start..input.out.glyphs.len() {
        let Some(glyph) = input.out.glyphs.get_mut(i) else { continue };
        let cluster = usize::try_from(glyph.cluster).unwrap_or(usize::MAX);
        if tab.is_none() && cluster >= input.trim && cluster < end {
            trailing_glyphs.push(u32::try_from(i - glyph_start).unwrap_or(u32::MAX));
            let advance = if text.style.writing_mode.is_vertical() { glyph.y_advance } else { glyph.x_advance };
            *input.trailing += advance;
            trailing_width += advance;
        }
        if let Some(source) = text.text.source_map.get(cluster) { glyph.cluster = *source; }
    }
    run.source_start = source_at(&text.text, start);
    run.source_end = source_at(&text.text, end.saturating_sub(1)).saturating_add(1);
    if let Some(record) = input.out.runs.get_mut(run_index) { *record = run; }
    input.parts.push(Part { run, node_id: text.node_id, level, tab, trailing: trailing_glyphs, trailing_width });
}
fn source_at(text: &CollapsedText, at: usize) -> u32 { text.source_map.get(at).copied().unwrap_or(u32::try_from(at).unwrap_or(u32::MAX)) }
fn atomic_dimensions(ctx: &mut LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace, parent_mode: WritingMode) -> Atomic {
    let Some(node) = ctx.boxes.get(id) else { return Atomic { fragment: None, size: PhysicalSize::default(), padding: PhysicalEdges::default(), border: PhysicalEdges::default(), margin: PhysicalEdges::default(), inline: 0.0, block: 0.0, margin_start: 0.0, margin_end: 0.0, level: 0 } };
    let (style, meta, kind) = (node.style.clone(), node.meta, node.kind);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let padding = padding(&style, Some(basis));
    let border = phys(style.border);
    let margin = margins(&style, Some(basis));
    let size = if kind == BoxKind::Replaced {
        crate::fc::replaced_oof::resolve_replaced_size(&style, &meta, space)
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
fn measure_items(items: &[Item], indent: f32, wrap: bool) -> IntrinsicSizes {
    let (mut min, mut max, mut segment, mut line, mut trailing) =
        (0.0f32, 0.0f32, 0.0f32, indent, 0.0f32);
    let mut first = true;
    for item in items {
        let width = item.width(line);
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
fn make_plans(input: PlanInput<'_>) -> Vec<Plan> {
    let PlanInput { items, space, exclusions, inline, block_origin, indent, height, wrap } = input;
    let mut plans = Vec::new();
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
            let width = item.width(first_indent + used);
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
    plans
}
fn clamp(plans: &mut Vec<Plan>, limit: Option<u32>) {
    let Some(limit) = limit else { return };
    let limit = usize::try_from(limit.max(1)).unwrap_or(usize::MAX);
    if plans.iter().filter(|p| p.visible).count() <= limit { return; }
    let end = plans.iter().enumerate().filter(|(_, p)| p.visible).nth(limit - 1).map_or(plans.len(), |(i, _)| i + 1);
    plans.truncate(end);
    if let Some(last) = plans.iter_mut().rev().find(|p| p.visible) { last.truncated = true; }
}
fn render_line(ctx: &mut LayoutCtx<'_>, input: LineRenderInput<'_>, oofs: &mut Vec<(BoxId, OofStaticPosition, bool)>, children: &mut Vec<FragmentId>, scroll: &mut PhysicalSize) -> Option<LineBox> {
    let LineRenderInput { items, shaped, plan, style, edges, container, height, quirks } = input;
    let origin = edges.logical.inline_start + plan.band.0 + plan.indent + align(style, plan);
    let block = edges.logical.block_start + plan.block;
    let mut line_items = Vec::new();
    let mut entries = visuals(items, plan, style.text_align);
    let order = visual_reorder_levels(&entries.iter().map(|entry| entry.level).collect::<Vec<_>>());
    let mut cursor = origin;
    for index in order {
        let Some(entry) = entries.get_mut(index) else { continue };
        match entry.item {
            Visual::Text(item, part) => {
                let Some(Item::Text(atom)) = items.get(item) else { cursor += entry.width; continue };
                let Some(part) = atom.parts.get(part) else { cursor += entry.width; continue };
                let start = usize::try_from(part.run.glyph_start).unwrap_or(0);
                let end = start.saturating_add(part.run.glyph_len as usize);
                let mut glyphs = shaped.glyphs.get(start..end).unwrap_or(&[]).to_vec();
                if part.tab.is_some() { set_tab_advance(&mut glyphs, entry.width, part.run.is_vertical); }
                if entry.trim_trailing { trim_glyphs(&mut glyphs, &part.trailing, part.run.is_vertical); }
                if entry.extra > 0.0 && !part.trailing.is_empty() { justify_glyphs(&mut glyphs, &part.trailing, entry.extra, part.run.is_vertical); }
                let (glyph_start, glyph_len) = ctx.fragments.push_glyphs(&glyphs);
                let rect = logical_rect(cursor, block, entry.width, height, container, style.writing_mode, style.direction);
                line_items.push(LineItem::TextRun { node_id: part.node_id, font_id: part.run.font_id, font_size_px: part.run.font_size_px, glyph_start, glyph_len, source_start: part.run.source_start, source_end: part.run.source_end, x: rect.x, y: rect.y, width: entry.width, is_rtl: part.run.is_rtl, is_vertical: part.run.is_vertical });
                cursor += entry.width;
            }
            Visual::Edge(item) => {
                let Some(Item::Edge(edge)) = items.get(item) else { cursor += entry.width; continue };
                let rect = logical_rect(cursor + edge.margin, block, (entry.width - edge.margin).max(0.0), height, container, style.writing_mode, style.direction);
                line_items.push(LineItem::InlineBoxDecoration { node_id: edge.node_id, rect, margin_offset_x: edge.margin, opacity: edge.opacity });
                cursor += entry.width;
            }
            Visual::Atomic(item) => {
                let Some(Item::Atomic(atom)) = items.get(item) else { cursor += entry.width; continue };
                let rect = logical_rect(cursor + atom.margin_start, block, atom.inline, atom.block, container, style.writing_mode, style.direction);
                if let Some(id) = atom.fragment {
                    if let Some(fragment) = ctx.fragments.get_mut(id) { fragment.border_rect.x = rect.x; fragment.border_rect.y = rect.y; }
                    children.push(id);
                    *scroll = PhysicalSize { width: scroll.width.max(rect.x + rect.width), height: scroll.height.max(rect.y + rect.height) };
                    line_items.push(LineItem::AtomicBox { fragment_id: id, x: rect.x, y: rect.y });
                }
                cursor += entry.width;
            }
        }
    }
    let (mut oof_cursor, mut used) = (origin, plan.indent);
    for i in plan.start..plan.end {
        if let Some(Item::Oof(id, fixed)) = items.get(i) {
            oofs.push((*id, OofStaticPosition { inline_offset: oof_cursor - edges.border_logical.inline_start, block_offset: block - edges.border_logical.block_start, inline_cb_rect: None }, *fixed));
        } else if let Some(item) = items.get(i) {
            let width = item.width(used);
            used += width;
            oof_cursor += width;
        }
    }
    if !plan.visible { return None; }
    let rect = logical_rect(edges.logical.inline_start + plan.band.0, block, plan.band.1 - plan.band.0, height, container, style.writing_mode, style.direction);
    let (ascent, descent) = metrics(ctx, items, plan, style, height, quirks);
    Some(LineBox { rect, baseline: ascent, ascent, descent, items: line_items, truncated_by_line_clamp: plan.truncated })
}
fn set_tab_advance(glyphs: &mut [ShapedGlyph], width: f32, vertical: bool) { if let Some(glyph) = glyphs.first_mut() { if vertical { glyph.y_advance = width; } else { glyph.x_advance = width; } } }
fn trim_glyphs(glyphs: &mut [ShapedGlyph], trailing: &[u32], vertical: bool) { for i in trailing { if let Some(glyph) = glyphs.get_mut(*i as usize) { if vertical { glyph.y_advance = 0.0; } else { glyph.x_advance = 0.0; } } } }
fn justify_glyphs(glyphs: &mut [ShapedGlyph], trailing: &[u32], extra: f32, vertical: bool) { let each = extra / trailing.len() as f32; for i in trailing { if let Some(glyph) = glyphs.get_mut(*i as usize) { if vertical { glyph.y_advance += each; } else { glyph.x_advance += each; } } } }
fn visuals(items: &[Item], plan: Plan, align: TextAlign) -> Vec<VisualItem> {
    let mut extras = vec![0.0; plan.end.saturating_sub(plan.start)];
    let gaps = if align == TextAlign::Justify && plan.wrapped { (plan.start..plan.end).filter(|i| (*i + 1 < plan.end || plan.trailing <= 0.0) && matches!(items.get(*i), Some(Item::Text(t)) if t.trailing_width > 0.0 && t.break_after && t.parts.iter().any(|p| !p.trailing.is_empty()))).count() } else { 0 };
    if gaps > 0 {
        let share = (plan.band.1 - plan.band.0 - plan.indent - (plan.used - plan.trailing).max(0.0)).max(0.0) / gaps as f32;
        for i in plan.start..plan.end {
            let gap = matches!(items.get(i), Some(Item::Text(text)) if text.trailing_width > 0.0 && text.break_after && text.parts.iter().any(|part| !part.trailing.is_empty()));
            if gap && (i + 1 < plan.end || plan.trailing <= 0.0) { extras[i - plan.start] = share; }
        }
    }
    let mut out = Vec::new();
    let mut logical = plan.indent;
    for i in plan.start..plan.end {
        match items.get(i) {
            Some(Item::Text(text)) => for (part_index, part) in text.parts.iter().enumerate() {
                let trim_trailing = i + 1 == plan.end && plan.trailing > 0.0 && part.trailing_width > 0.0;
                let trimmed = if trim_trailing { part.trailing_width } else { 0.0 };
                let extra = if part.trailing.is_empty() || trim_trailing { 0.0 } else { extras[i - plan.start] };
                let width = (part.width(logical) - trimmed).max(0.0) + extra;
                out.push(VisualItem { level: part.level, width, extra, trim_trailing, item: Visual::Text(i, part_index) });
                logical += width;
            },
            Some(Item::Edge(edge)) => { out.push(VisualItem { level: edge.level, width: edge.width, extra: 0.0, trim_trailing: false, item: Visual::Edge(i) }); logical += edge.width; }
            Some(Item::Atomic(atom)) => { let width = atom.inline + atom.margin_start + atom.margin_end; out.push(VisualItem { level: atom.level, width, extra: 0.0, trim_trailing: false, item: Visual::Atomic(i) }); logical += width; }
            _ => {}
        }
    }
    out
}
fn metrics(ctx: &LayoutCtx<'_>, items: &[Item], plan: Plan, style: &BoxStyle, height: f32, quirks: bool) -> (f32, f32) {
    let root = ks_text::fonts::FontRegistry::fallback_metrics(style.font_size);
    let (mut ascent, mut descent) = if quirks { (0.0, 0.0) } else { (root.ascent, root.descent) };
    for item in items.get(plan.start..plan.end).unwrap_or(&[]) {
        let Item::Text(text) = item else { continue };
        for part in &text.parts {
            let font = FontId::from_index(part.run.font_id);
            let m = font
                .and_then(|id| ctx.text.fonts.metrics(id, part.run.font_size_px))
                .unwrap_or_else(|| {
                    ks_text::fonts::FontRegistry::fallback_metrics(part.run.font_size_px)
                });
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
fn line_height(style: &BoxStyle, items: &[Item]) -> f32 {
    let mut height = style.line_height.unwrap_or(style.font_size).max(0.0);
    for item in items {
        match item {
            Item::Text(text) => for part in &text.parts { height = height.max(part.run.font_size_px); },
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
fn inline_edge(node: &BoxNode, basis: f32, start: bool, wrap: bool) -> Edge {
    let s = &node.style;
    let p = padding(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let b = phys(s.border).to_logical(s.writing_mode, s.direction);
    let m = margins(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let (width, margin) = if start { (p.inline_start + b.inline_start + m.inline_start, m.inline_start) } else { (p.inline_end + b.inline_end + m.inline_end, m.inline_end) };
    Edge { node_id: node.node_id, width, margin, opacity: s.opacity, level: u8::from(s.direction == Direction::Rtl), break_after: !start && wrap }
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
fn phys([top, right, bottom, left]: [f32; 4]) -> PhysicalEdges { PhysicalEdges { top, right, bottom, left } }
fn axis_size(value: LengthPctAuto, min: LengthPctAuto, max: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: crate::style_extract::BoxSizing, intrinsic: f32) -> f32 {
    let resolve = |v: LengthPctAuto| v.resolve(basis).filter(|v| v.is_finite()).map(|v| if sizing == crate::style_extract::BoxSizing::BorderBox { (v - pb).max(0.0) } else { v.max(0.0) });
    let min = resolve(min).unwrap_or(0.0);
    resolve(value).unwrap_or(intrinsic.max(0.0)).max(min).min(resolve(max).unwrap_or(f32::INFINITY).max(min))
}
fn content(text: &str, mode: ks_text::bidi_segment::WhiteSpaceMode) -> bool {
    text.chars().any(|c| !c.is_whitespace()) || (!mode.collapses_spaces() && !text.is_empty()) || text.contains('\n')
}
fn mandatory_char(c: char) -> bool { matches!(c, '\n' | '\u{2028}' | '\u{2029}') }
fn oof(style: &BoxStyle) -> bool { matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) }
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::box_tree::{BoxNode, BoxTree};
    use crate::context::{FloatBandSide, FloatExclusion};
    use crate::fragment::{FragmentTree, LayoutCache};
    use crate::style_extract::LengthPct;
    use ks_text::bidi_segment::WhiteSpaceMode;
    use ks_text::TextContext;
    fn root(tree: &mut BoxTree, style: BoxStyle) -> BoxId { let id = tree.alloc_box(BoxNode::new(BoxKind::Block, None, style)); tree.set_root(id); id }
    fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) { let id = tree.alloc_box(BoxNode::text_box(None, value.into(), style)); tree.append_child(parent, id); }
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
            let x = lines(&frags, id)[0].items.iter().find_map(|i| if let LineItem::TextRun { x, .. } = i { Some(*x) } else { None }).unwrap_or(-1.0);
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
        let inline = tree.alloc_box(BoxNode::new(BoxKind::Inline, None, BoxStyle::default())); tree.append_child(root, inline);
        text(&mut tree, inline, "\u{200E}\u{2066}\u{2069}", BoxStyle::default());
        let (frags, id) = run(&tree, root, 100.0, &mut ExclusionSpace::new()); assert!(lines(&frags, id).is_empty());
    }
    #[test] fn intrinsic_min_content_is_at_most_max_content() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, text_indent: LengthPct::Px(3.0), ..BoxStyle::default() }); text(&mut tree, root, "two words", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (mut tx, mut frags, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(100.0, 100.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let mut ctx = LayoutCtx::new(None, &tree, &mut tx, &mut frags, &mut cache); let sizes = measure_inline(&mut ctx, root, &space);
        assert!(sizes.min_content <= sizes.max_content); }
}
}
pub use inner::{layout_inline, measure_inline};
