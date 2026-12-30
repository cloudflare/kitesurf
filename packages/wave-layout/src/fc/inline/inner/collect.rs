// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collection of inline items from boxes and the DOM.

use crate::{BoxId, FragmentId};
use crate::box_tree::{BoxKind, BoxNode, BoxTree, is_inline_level_box, StyleId};
use crate::context::ConstraintSpace;
use crate::fc::LayoutCtx;
use crate::fc::ruby::BaseContent;
use crate::fragment::{FragmentInit, LineItem, needs_stand_in};
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{
    BoxStyle, DisplayMode, FloatSide, is_filtered_inline, is_relative_inline, LengthPct,
    PositionKind, VerticalAlign,
};
use style::values::computed::UnicodeBidi;
use super::{
    ActiveSpan, ATOMIC_PLACEHOLDER, DomVisit, Edge, is_bidi_control_char, Item, NodeId, oof, Raw,
    RawText, RelativeOwner, RubyMark, style_by_id, TextPiece, Visit,
};
use super::bidi::{bidi_wrap_chars, computed_unicode_bidi, inline_bidi_wrap};
use super::emit::{push_span_up, span_own_range, span_report_range};
use super::fonts::{parent_metrics, style_font_box, style_font_metrics};
use super::geometry::{central_split, inline_edges};
use super::scratch::InlineScratch;
use super::shape::{is_collapsible_space, leading_extents};
use super::super::baseline::BaselineShift;
use super::super::first_line::{
    first_line_break_before, first_line_marker, first_line_note_break, first_line_style_at,
    split_first_line_text,
};
use wave_dom::flat_tree::{flat_parent, for_each_flat_child};
use wave_dom::NodeKind;
use wave_text::bidi_segment::{collapse_whitespace_into_ascii_flag, WhiteSpaceMode};

/// Whether an inline element reports only its own padding, border and font box. Nothing of its
/// own paints, moves or stacks, so its rect may take in the border boxes of its children.
pub(super) fn inline_is_plain(
    ctx: &LayoutCtx<'_>,
    node_id: Option<NodeId>,
    style: &BoxStyle,
) -> bool {
    if !style.joins_children() {
        return false;
    }
    let (Some(doc), Some(node_id)) = (ctx.doc, node_id) else {
        return false;
    };
    doc.with_computed_style(node_id, |cv| !crate::style_extract::paints_own_box(cv))
        .unwrap_or(false)
}

/// Whether an inline element keeps a stand-in fragment when its line is not kept. A plain element
/// has no box of its own, so a reader gets its rect from the lines it is on. A ruby part's
/// stand-in carries the space its annotation takes, which those lines alone do not.
pub(super) fn inline_needs_stand_in(
    ctx: &LayoutCtx<'_>,
    node_id: Option<NodeId>,
    style: &BoxStyle,
    plain: bool,
) -> bool {
    let Some(node_id) = node_id else { return true };
    if style.display.is_ruby_part() || style.display == DisplayMode::BlockRuby {
        return true;
    }
    if !plain || style.anchor_rare().is_some() || ctx.boxes.is_split_inline(node_id) {
        return true;
    }
    // Print reads the rect of evicted text for `break-*` intents, which only a stand-in holds.
    let is_auto =
        |value: crate::style_extract::BreakValue| value == crate::style_extract::BreakValue::Auto;
    let has_auto_breaks = is_auto(style.break_before())
        && is_auto(style.break_after())
        && is_auto(style.break_inside());
    !has_auto_breaks
}
/// Whether each plan holds an item of an element that keeps a stand-in, so only those lines render.
pub(super) fn stand_in_plans(s: &InlineScratch) -> Vec<bool> {
    let (mut flags, mut open) = (vec![false; s.plans.len()], 0u32);
    for (pi, plan) in s.plans.iter().enumerate() {
        let mut flagged = open > 0;
        for i in plan.start..plan.end {
            let Some(Item::Edge(index)) = s.items.get(i).copied() else {
                continue;
            };
            let Some(edge) = s.edges_pool.get(index as usize).copied() else {
                continue;
            };
            if edge.node_id.is_none() || !edge.stand_in {
                continue;
            }
            flagged = true;
            if edge.start {
                open += 1;
            } else {
                open = open.saturating_sub(1);
            }
        }
        flags[pi] = flagged;
    }
    flags
}
/// Mark the edge nodes and wide spans of the lines `render_line` skips. Every span here is plain
/// and needs no stand-in, so its rect on the line is never read; only its node and wide flag stay.
#[inline(never)]
pub(super) fn note_plain_spans(s: &mut InlineScratch, mode: WritingMode, render: &[bool]) {
    let InlineScratch {
        items,
        edges_pool,
        plans,
        wide_spans,
        seen_nodes,
        span_stack: spans,
        ..
    } = s;
    spans.clear();
    for (pi, plan) in plans.iter().enumerate() {
        let note = !render.get(pi).copied().unwrap_or(false);
        for span in spans.iter_mut() {
            (span.top, span.bottom) = span_own_range(span, 0.0, 0.0, 0.0, mode);
            span.union_ok = true;
        }
        for i in plan.start..plan.end {
            let Some(Item::Edge(index)) = items.get(i).copied() else {
                continue;
            };
            let Some(edge) = edges_pool.get(index as usize).copied() else {
                continue;
            };
            if edge.start {
                let mut span = ActiveSpan {
                    node: edge.node_id,
                    generated_by: edge.generated_by,
                    min_x: 0.0,
                    max_x: 1.0,
                    opacity: edge.opacity,
                    offset_x: edge.offset_x,
                    offset_y: edge.offset_y,
                    ascent: edge.ascent,
                    descent: edge.descent,
                    base: edge.base,
                    shift: 0.0,
                    cut_start: edge.cut_start,
                    clone: edge.clone,
                    clone_start: edge.width,
                    clone_end: edge.other_width,
                    carried_start: 0.0,
                    carried_end: 0.0,
                    carried: false,
                    before: 0.0,
                    plain: edge.plain,
                    stand_in: edge.stand_in,
                    counts_up: edge.counts_up,
                    has_margin: edge.has_margin,
                    union_ok: true,
                    top: 0.0,
                    bottom: 0.0,
                };
                (span.top, span.bottom) = span_own_range(&span, 0.0, 0.0, 0.0, mode);
                spans.push(span);
            } else {
                let is_own = |span: &ActiveSpan| {
                    span.node == edge.node_id && span.generated_by == edge.generated_by
                };
                let Some(pos) = spans.iter().rposition(is_own) else {
                    continue;
                };
                let span = spans.remove(pos);
                let range = span_report_range(&mut *wide_spans, &span, 0.0, 0.0, 0.0, mode);
                seen_nodes.extend(
                    span.node
                        .filter(|node| note && seen_nodes.last() != Some(node)),
                );
                push_span_up(spans, pos, &span, range);
            }
        }
        if plan.start == plan.end {
            continue;
        }
        for index in (0..spans.len()).rev() {
            let span = spans[index];
            let range = span_report_range(&mut *wide_spans, &span, 0.0, 0.0, 0.0, mode);
            seen_nodes.extend(
                span.node
                    .filter(|node| note && seen_nodes.last() != Some(node)),
            );
            push_span_up(spans, index, &span, range);
        }
    }
}

/// Whether a direct inline child element's border box joins its parent's rect on a line: it is an
/// element on the baseline that, outside quirks mode, shares its parent's font ascent and descent.
fn child_counts_up(
    fonts: &wave_text::fonts::FontRegistry,
    node_id: Option<NodeId>,
    style: &BoxStyle,
    parent: Option<&BoxStyle>,
    quirks: bool,
) -> bool {
    if node_id.is_none()
        || !matches!(style.vertical_align, VerticalAlign::Baseline)
        || style.has_margin()
    {
        return false;
    }
    let Some(parent) = parent else { return false };
    quirks || same_font_box(fonts, style, parent)
}

fn same_font_box(fonts: &wave_text::fonts::FontRegistry, a: &BoxStyle, b: &BoxStyle) -> bool {
    let alike = a.font_size == b.font_size
        && a.font_weight == b.font_weight
        && a.font_style == b.font_style
        && a.font_stretch() == b.font_stretch()
        && a.generic_family == b.generic_family
        && a.font_families == b.font_families;
    alike || style_font_box(fonts, a) == style_font_box(fonts, b)
}
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(super) fn collect(
    ctx: &mut LayoutCtx<'_>,
    root: BoxId,
    space: &ConstraintSpace,
    relative_block: Option<f32>,
    s: &mut InlineScratch,
) {
    let style_id = ctx.boxes.get(root).map(|box_node| box_node.style_id);
    let (open, close) = root_bidi_wrap(ctx, root);
    if let Some(style_id) = style_id {
        push_bidi_open(s, open, style_id);
    }
    collect_root(ctx, root, space, relative_block, s);
    if let Some(style_id) = style_id {
        push_bidi_close(s, close, style_id);
    }
}

// The paragraph root's own override wraps its whole inline content. Isolate adds nothing to a
// paragraph that is already its own, and plaintext picks a base direction per paragraph instead.
fn root_bidi_wrap(ctx: &LayoutCtx<'_>, root: BoxId) -> (&'static str, &'static str) {
    let Some(node) = ctx.boxes.get(root).and_then(|box_node| box_node.node_id) else {
        return ("", "");
    };
    let Some(style) = ctx.boxes.style(root) else {
        return ("", "");
    };
    let ub = computed_unicode_bidi(ctx.doc, Some(node));
    if !matches!(
        ub,
        UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride | UnicodeBidi::Embed
    ) {
        return ("", "");
    }
    bidi_wrap_chars(ub, style.direction == Direction::Rtl)
}

fn collect_root(
    ctx: &mut LayoutCtx<'_>,
    root: BoxId,
    space: &ConstraintSpace,
    relative_block: Option<f32>,
    s: &mut InlineScratch,
) {
    let boxes = ctx.boxes;
    let quirks = space.quirks_mode
        || ctx
            .doc
            .is_some_and(|doc| doc.quirks_mode() != style::context::QuirksMode::NoQuirks);
    if let (Some(root_box), Some(doc)) = (boxes.get(root), ctx.doc) {
        if root_box.is_inline_dom_direct() {
            if let Some(root_node) = root_box.node_id {
                let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
                let block_basis = space.pct_block.or(space.fixed_block);
                push_dom_children_rev(
                    doc,
                    root_node,
                    root_box.style_id,
                    0.0,
                    0.0,
                    BaselineShift::default(),
                    s,
                );
                collect_direct_dom(ctx, doc, basis, block_basis, space.writing_mode, quirks, s);
                return;
            }
        }
    }
    let root_node_id = boxes.get(root).and_then(|b| b.node_id);
    let carry_owner = root_node_id.is_some() && ctx.doc.is_some();
    let mut owners: Vec<CbOwner> = Vec::new();
    if let Some(root_node) = boxes.get(root) {
        if root_node.kind == BoxKind::Text {
            if root_node.is_placeholder_line() {
                push_break(s, root_node.style_id, None);
                return;
            }
            let original = root_node.style_id;
            let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
            first_line_break_before(s, offset);
            let style_id = first_line_style_at(ctx, s, root_node.node_id, original, offset);
            let white_space = style_by_id(boxes, &s.dom_styles, style_id).white_space;
            let first_line = first_line_marker(s, offset);
            let start = s.collapsed_buf.len();
            let (mut seen, mut prior_space) = (false, false);
            push_collapsed_text(
                s,
                ctx.box_text(root),
                root_node.node_id,
                Some(root),
                style_id,
                white_space,
                &mut seen,
                &mut prior_space,
                0.0,
                0.0,
                None,
                BaselineShift::default(),
                first_line,
                boxes.is_symbol_marker_text(root),
            );
            note_text_piece(ctx, s, root, root_node, ctx.box_text(root), start);
            split_first_line_text(s, original, start);
            return;
        }
    }
    s.child_buf.clear();
    s.child_buf.extend(boxes.children(root));
    for &id in s.child_buf.iter().rev() {
        s.visit_stack
            .push(Visit::Enter(id, 0.0, 0.0, BaselineShift::default()));
    }
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let root_display = boxes.style(root).map(|style| style.display);
    let ruby_base = root_display == Some(DisplayMode::RubyBaseContainer);
    let ruby_part = ruby_base || root_display == Some(DisplayMode::RubyText);
    let (mut seen, mut prior_space) = (ruby_base && space.ruby_keeps_space, false);
    let is_ruby = |id: StyleId| {
        matches!(
            boxes.style_by_id(id).display,
            DisplayMode::Ruby | DisplayMode::BlockRuby
        )
    };
    let mut open_rubies = 0usize;
    while let Some(visit) = s.visit_stack.pop() {
        let (id, off_x, off_y, base) = match visit {
            Visit::Exit(edge, close, style_id) => {
                if carry_owner {
                    owners.pop();
                }
                push_bidi_close(s, close, style_id);
                s.raw.push(Raw::Edge(edge, false));
                open_rubies -= usize::from(is_ruby(style_id));
                continue;
            }
            Visit::Enter(id, x, y, base) => (id, x, y, base),
        };
        let Some(node) = boxes.get(id) else { continue };
        let scope = owners.last().copied().unwrap_or_default();
        let is_break = node.kind == BoxKind::Inline && is_br_node(ctx, node.node_id);
        if !is_break {
            first_line_break_before(s, u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX));
        }
        let node_style = boxes.style_by_id(node.style_id);
        if oof(node_style) {
            if node.is_outside_marker() {
                continue;
            }
            let fixed = node_style.position == PositionKind::Fixed;
            let owner = if carry_owner {
                carried_owner(ctx, s, node.node_id, scope, fixed)
            } else {
                inline_cb_owner(ctx, node.node_id, root_node_id, fixed, s)
            };
            if node_style.original_inline_level() {
                s.raw.push(Raw::Oof(id, fixed, owner, (off_x, off_y)));
            } else {
                s.raw.push(Raw::OofBlock(id, fixed, owner, (off_x, off_y)));
            }
            continue;
        }
        match node.kind {
            BoxKind::Text => {
                if node.is_placeholder_line() {
                    push_break(s, node.style_id, None);
                    seen = false;
                    prior_space = false;
                    continue;
                }
                let owner = if carry_owner {
                    carried_owner(ctx, s, node.node_id, scope, false)
                } else {
                    inline_cb_owner(ctx, node.node_id, root_node_id, false, s)
                };
                let original = node.style_id;
                let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                let style_id = first_line_style_at(ctx, s, node.node_id, original, offset);
                let white_space = style_by_id(boxes, &s.dom_styles, style_id).white_space;
                let first_line = first_line_marker(s, offset);
                let start = s.collapsed_buf.len();
                push_collapsed_text(
                    s,
                    ctx.box_text(id),
                    node.node_id,
                    Some(id),
                    style_id,
                    white_space,
                    &mut seen,
                    &mut prior_space,
                    off_x,
                    off_y,
                    owner,
                    base,
                    first_line,
                    boxes.is_symbol_marker_text(id),
                );
                // Nothing breaks the line inside a ruby.
                if (ruby_part || open_rubies > 0)
                    && white_space.preserves_newlines()
                    && s.collapsed_buf[start..].contains('\n')
                {
                    let text = s.collapsed_buf.split_off(start).replace('\n', " ");
                    s.collapsed_buf.push_str(&text);
                }
                note_text_piece(ctx, s, id, node, ctx.box_text(id), start);
                split_first_line_text(s, original, start);
            }
            BoxKind::Inline => {
                if is_break && (ruby_part || open_rubies > 0) {
                    push_collapsed_text(
                        s,
                        " ",
                        node.node_id,
                        Some(id),
                        node.style_id,
                        WhiteSpaceMode::Pre,
                        &mut seen,
                        &mut prior_space,
                        off_x,
                        off_y,
                        None,
                        base,
                        None,
                        false,
                    );
                    continue;
                }
                if is_br_node(ctx, node.node_id) {
                    first_line_note_break(
                        s,
                        u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX),
                    );
                    push_break(s, node.style_id, node.node_id);
                    seen = false;
                    prior_space = false;
                    continue;
                }
                if is_element(ctx, node.node_id, "wbr") {
                    push_break_chance(s);
                    continue;
                }
                if carry_owner {
                    let style = boxes.style_by_id(node.style_id);
                    owners.push(child_owner(node.node_id, root_node_id, style, scope));
                }
                let original_style = node.style_id;
                let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                let style_id = first_line_style_at(ctx, s, node.node_id, original_style, offset);
                let effective_style = (style_id != original_style)
                    .then(|| style_by_id(boxes, &s.dom_styles, style_id).clone());
                let node_style = effective_style.as_ref().unwrap_or(node_style);
                s.size_use.basis |= uses_basis(node_style);
                let (rx, ry) = relative_inline_offset(node_style, basis, relative_block);
                let (rx, ry) = if space.writing_mode.is_vertical() {
                    (ry, rx)
                } else {
                    (rx, ry)
                };
                let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                let metrics = style_font_metrics(&ctx.text.fonts, node_style);
                let mut extents = leading_extents(&metrics, node_style);
                if s.central_baseline {
                    let (over, under) = central_split(extents.over, extents.under);
                    extents.over = over;
                    extents.under = under;
                }
                let base = s
                    .alignment
                    .child(base, node_style.vertical_align, extents, || {
                        let parent = node
                            .parent
                            .and_then(|parent| boxes.get(parent))
                            .map_or(node.style_id, |parent| parent.style_id);
                        parent_metrics(&ctx.text.fonts, boxes.style_by_id(parent))
                    });
                let generated_by = node.node_id.is_none().then_some(id);
                let central = s.central_baseline;
                let piece_cut_start = boxes.get(id).is_some_and(BoxNode::is_piece_cut_start);
                let piece_cut_end = boxes.get(id).is_some_and(BoxNode::is_piece_cut_end);
                // An alt-text image is a line box: its height follows line-height.
                let line_box_height = node.node_id.is_some_and(|nid| {
                    ctx.doc.is_some_and(|doc| {
                        doc.element(nid)
                            .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "img")
                    })
                });
                let trimmed = crate::fc::text_box::inline_box_metrics(&ctx.text.fonts, node_style);
                let (edge_ascent, edge_descent) = if line_box_height {
                    (extents.over, extents.under)
                } else if let Some((over, under)) = trimmed {
                    (over, under)
                } else {
                    (metrics.ascent, metrics.descent)
                };
                let edge_central = central && trimmed.is_none();
                let plain = inline_is_plain(ctx, node.node_id, node_style);
                let stand_in = inline_needs_stand_in(ctx, node.node_id, node_style, plain);
                let counts_up = child_counts_up(
                    &ctx.text.fonts,
                    node.node_id,
                    node_style,
                    node.parent
                        .and_then(|parent| boxes.get(parent))
                        .map(|parent| boxes.style_by_id(parent.style_id)),
                    quirks,
                );
                let (start, end) = inline_edges(
                    node.node_id,
                    node_style,
                    basis,
                    cur_x,
                    cur_y,
                    edge_ascent,
                    edge_descent,
                    edge_central,
                );
                let is_ruby_edge = is_ruby(node.style_id);
                let start = Edge {
                    is_ruby: is_ruby_edge,
                    generated_by,
                    extents,
                    base,
                    plain,
                    stand_in,
                    counts_up,
                    cut_start: piece_cut_start,
                    ..start
                };
                let end = Edge {
                    is_ruby: is_ruby_edge,
                    generated_by,
                    extents,
                    base,
                    plain,
                    stand_in,
                    counts_up,
                    cut_end: piece_cut_end,
                    ..end
                };
                let (open, close) = inline_bidi_wrap(ctx.doc, node.node_id, node_style.direction);
                s.raw.push(Raw::Edge(start, true));
                s.visit_stack.push(Visit::Exit(end, close, node.style_id));
                open_rubies += usize::from(is_ruby(node.style_id));
                push_bidi_open(s, open, node.style_id);
                s.child_buf.clear();
                s.child_buf.extend(boxes.children(id));
                for &cid in s.child_buf.iter().rev() {
                    s.visit_stack.push(Visit::Enter(cid, cur_x, cur_y, base));
                }
            }
            _ if node_style.float != FloatSide::None => s.raw.push(Raw::Float(id, off_x, off_y)),
            BoxKind::Ruby => {
                let owner = if carry_owner {
                    carried_owner(ctx, s, node.node_id, scope, false)
                } else {
                    inline_cb_owner(ctx, node.node_id, root_node_id, false, s)
                };
                let keeps_space = seen && !prior_space;
                let space_after = push_ruby(ctx, s, id, owner, base, keeps_space);
                // The annotation's text stands between the base and what follows.
                if s.rubies.last().is_some_and(|mark| mark.has_annotation) {
                    prior_space = false;
                } else if let Some(space_after) = space_after {
                    prior_space = space_after;
                }
                seen = true;
            }
            _ if is_inline_level_box(node.kind, node_style.display) => {
                let owner = if carry_owner {
                    carried_owner(ctx, s, node.node_id, scope, false)
                } else {
                    inline_cb_owner(ctx, node.node_id, root_node_id, false, s)
                };
                let base = s.alignment.atomic(base, node_style.vertical_align);
                push_atomic(s, id, owner, base, (off_x, off_y));
                seen = true;
                prior_space = false;
            }
            _ => {}
        }
    }
    if !s.rubies.is_empty() {
        mark_line_ends(s, ruby_base && !space.ruby_ends_line);
    }
    if ruby_base && prior_space && !space.ruby_ends_line {
        keep_last_space(s);
    }
}

/// Find the ruby columns with nothing but white space and annotations behind them on the line.
fn mark_line_ends(s: &mut InlineScratch, mut has_content: bool) {
    let mut column = s.rubies.len();
    // A space with no text at all between it and the end of the paragraph is not there.
    let mut at_end = !has_content;
    for item in s.raw.iter().rev() {
        match item {
            Raw::Text(text) => {
                let range = text.start as usize..(text.start + text.len) as usize;
                let text = s.collapsed_buf.get(range).unwrap_or_default();
                let is_visible = text
                    .chars()
                    .any(|ch| ch != ' ' && !is_bidi_control_char(ch));
                has_content |= is_visible || (!at_end && text.contains(' '));
                at_end &= !is_visible;
            }
            Raw::Break(..) => (has_content, at_end) = (false, true),
            Raw::Atomic(..) => (has_content, at_end) = (true, false),
            Raw::Ruby(..) => {
                let Some(mark) = column
                    .checked_sub(1)
                    .and_then(|index| s.rubies.get_mut(index))
                else {
                    return;
                };
                column -= 1;
                mark.ends_line = !has_content;
                at_end &= !mark.has_annotation;
                has_content |= mark.content == BaseContent::Visible
                    || (mark.content == BaseContent::Spaces && !at_end);
                at_end &= mark.content != BaseContent::Visible;
            }
            _ => {}
        }
    }
}

/// The last space of a ruby base stays when the text after the column is on the same line, so
/// it must not hang as it would at the end of an ordinary line.
fn keep_last_space(s: &mut InlineScratch) {
    let Some(Raw::Text(text)) = s
        .raw
        .iter_mut()
        .rev()
        .find(|item| matches!(item, Raw::Text(_)))
    else {
        return;
    };
    let end = (text.start + text.len) as usize;
    if end != s.collapsed_buf.len() || !s.collapsed_buf.ends_with(' ') {
        return;
    }
    s.collapsed_buf.pop();
    s.collapsed_buf.push('\u{A0}');
    text.len += 1;
    text.is_ascii = false;
}

/// Record the boxes of a line's inline elements when the line itself is not kept.
pub(super) fn keep_inline_pieces(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    line: &[LineItem],
    pieces: &mut Vec<FragmentId>,
) {
    for item in line {
        if !needs_stand_in(item) {
            continue;
        }
        if let LineItem::InlineBoxDecoration {
            node_id: Some(node),
            rect,
            ..
        } = item
        {
            pieces.push(ctx.fragments.alloc_fragment(FragmentInit::new(
                box_id,
                Some(*node),
                *rect,
            )));
        }
    }
}

fn is_br_node(ctx: &LayoutCtx<'_>, node_id: Option<NodeId>) -> bool {
    is_element(ctx, node_id, "br")
}

pub(super) fn is_element(ctx: &LayoutCtx<'_>, node_id: Option<NodeId>, name: &str) -> bool {
    let Some(doc) = ctx.doc else { return false };
    node_id
        .and_then(|id| doc.element(id))
        .is_some_and(|el| &**doc.tag_name(el) == name)
}

fn inline_cb_owner(
    ctx: &mut LayoutCtx<'_>,
    node_id: Option<NodeId>,
    root_node: Option<NodeId>,
    fixed: bool,
    s: &mut InlineScratch,
) -> Option<NodeId> {
    let doc = ctx.doc?;
    let mut current = node_id.and_then(|id| flat_parent(doc, id));
    while let Some(anc) = current {
        if Some(anc) == root_node {
            break;
        }
        current = flat_parent(doc, anc);
        if doc.element(anc).is_none() {
            continue;
        }
        // A filter establishes a containing block even when its pixels are unchanged.
        // Relative positioning alone only captures absolutely positioned descendants.
        let owns = doc.with_computed_style(anc, |cv| {
            is_filtered_inline(cv) || (!fixed && is_relative_inline(cv))
        });
        if owns != Some(true) {
            continue;
        }
        return ensure_relative_owner(ctx, s, anc);
    }
    None
}

// Carried inline owner: fixed boxes skip relative ancestors, so they track filters separately.
#[derive(Clone, Copy, Default)]
struct CbOwner {
    any: Option<NodeId>,
    filtered: Option<NodeId>,
}

fn child_owner(
    node_id: Option<NodeId>,
    root_node: Option<NodeId>,
    style: &BoxStyle,
    parent: CbOwner,
) -> CbOwner {
    let Some(node_id) = node_id else {
        return parent;
    };
    let owns = style.display.is_inline_element() && Some(node_id) != root_node;
    let filtered = owns && (style.has_filter() || style.has_backdrop_filter());
    if !filtered && !(owns && style.position == PositionKind::Relative) {
        return parent;
    }
    CbOwner {
        any: Some(node_id),
        filtered: filtered.then_some(node_id).or(parent.filtered),
    }
}

fn carried_owner(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    node_id: Option<NodeId>,
    scope: CbOwner,
    fixed: bool,
) -> Option<NodeId> {
    let owner = if fixed { scope.filtered } else { scope.any };
    ensure_relative_owner(ctx, s, node_id.and(owner)?)
}

fn ensure_relative_owner(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    owner: NodeId,
) -> Option<NodeId> {
    if !s.relative_owners.contains_key(&owner) {
        let sid = resolve_dom_style(ctx, s, owner)?;
        s.relative_owners.insert(owner, RelativeOwner::new(sid));
    }
    Some(owner)
}

fn uses_basis(style: &BoxStyle) -> bool {
    style.position == PositionKind::Relative
        || style.margin.iter().any(|value| value.has_percentage())
        || style
            .padding()
            .iter()
            .any(|value| !matches!(value, LengthPct::Px(_)))
}
pub(super) fn relative_inline_offset(
    style: &BoxStyle,
    basis: f32,
    block_basis: Option<f32>,
) -> (f32, f32) {
    if style.position != PositionKind::Relative {
        return (0.0, 0.0);
    }
    let [top, right, bottom, left] = style.inset();
    let (left, right) = (left.resolve(Some(basis)), right.resolve(Some(basis)));
    let (top, bottom) = (top.resolve(block_basis), bottom.resolve(block_basis));
    let x = match style.direction {
        Direction::Ltr => left.or(right.map(|value| -value)),
        Direction::Rtl => right.map(|value| -value).or(left),
    }
    .unwrap_or(0.0);
    let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
    (x, y)
}

fn push_bidi_marker(s: &mut InlineScratch, text: &str, style_id: StyleId) {
    if text.is_empty() {
        return;
    }
    let start = s.collapsed_buf.len();
    s.collapsed_buf.push_str(text);
    let len = s.collapsed_buf.len() - start;
    s.raw.push(Raw::Bidi {
        start: u32::try_from(start).unwrap_or(u32::MAX),
        len: u32::try_from(len).unwrap_or(u32::MAX),
        style_id,
    });
}

fn push_bidi_open(s: &mut InlineScratch, open: &'static str, style_id: StyleId) {
    if !open.is_empty() {
        s.bidi_open.push(open);
    }
    push_bidi_marker(s, open, style_id);
}

fn push_bidi_close(s: &mut InlineScratch, close: &'static str, style_id: StyleId) {
    if !close.is_empty() {
        s.bidi_open.pop();
    }
    push_bidi_marker(s, close, style_id);
}

pub(super) fn push_atomic(
    s: &mut InlineScratch,
    id: BoxId,
    owner: Option<NodeId>,
    base: BaselineShift,
    shift: (f32, f32),
) {
    let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
    s.collapsed_buf.push(ATOMIC_PLACEHOLDER);
    s.raw.push(Raw::Atomic(id, owner, base, offset, shift));
}

/// Reports whether the base ends in a space, if it has any text.
fn push_ruby(
    ctx: &LayoutCtx<'_>,
    s: &mut InlineScratch,
    id: BoxId,
    owner: Option<NodeId>,
    base: BaselineShift,
    keeps_space: bool,
) -> Option<bool> {
    let ends = crate::fc::ruby::base_text_ends(ctx, id, keeps_space);
    let start = s.collapsed_buf.len();
    s.collapsed_buf.push(ends.first);
    if !ends.single {
        s.collapsed_buf.push(ends.last);
    }
    let as_u32 = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    let mark = RubyMark {
        start: as_u32(start),
        len: as_u32(s.collapsed_buf.len() - start),
        keeps_space,
        content: ends.content,
        has_annotation: crate::fc::ruby::has_annotation(ctx, id),
        ends_line: false,
    };
    s.rubies.push(mark);
    s.raw.push(Raw::Ruby(id, owner, base, mark));
    (ends.content != BaseContent::Nothing).then_some(ends.space_after)
}

// A forced break ends the bidi paragraph, and with it every open embedding, override and isolate.
// CSS reopens those after the break, or the rest of the inline box would lose its own direction.
fn push_break(s: &mut InlineScratch, style_id: StyleId, node: Option<NodeId>) {
    s.collapsed_buf.push('\n');
    for open in &s.bidi_open {
        s.collapsed_buf.push_str(open);
    }
    s.raw.push(Raw::Break(style_id, node));
}

/// A `<wbr>`: a place where the line may break whatever `white-space` says. It ends the shaping of
/// the text before it, takes no room and has no box.
fn push_break_chance(s: &mut InlineScratch) {
    s.collapsed_buf.push('\u{200B}');
    s.raw.push(Raw::BreakChance);
}

fn note_text_piece(
    ctx: &LayoutCtx<'_>,
    s: &mut InlineScratch,
    id: BoxId,
    text_box: &BoxNode,
    raw_text: &str,
    start: usize,
) {
    let (Some(node), Some(slice)) = (text_box.node_id, ctx.boxes.text_slice(id, text_box)) else {
        return;
    };
    let is_spaced = |text: &str| text.starts_with(|ch: char| ch.is_ascii_whitespace());
    // Text after a floated letter starts its line, so its leading space collapses away there.
    // The space still ends the letter's word.
    let lost_space = is_spaced(raw_text) && !is_spaced(&s.collapsed_buf[start..]);
    let is_empty = s.collapsed_buf.len() == start;
    let start = u32::try_from(start).unwrap_or(u32::MAX);
    if !is_empty {
        s.add_source_offset(start, slice.collapsed_start);
    }
    s.text_pieces.push(TextPiece {
        node,
        start,
        letter_box: ctx.boxes.first_letter_box(text_box),
        continues_word: slice.continues_word && !lost_space,
    });
}

/// Whether collapsing `text` after a space, or at the start of a line, drops the space it starts
/// with. One before a kept newline goes either way.
fn loses_leading_space(text: &str, white_space: WhiteSpaceMode) -> bool {
    let is_kept = |ch: char| white_space.preserves_newlines() && matches!(ch, '\n' | '\r');
    let rest = text.trim_start_matches(|ch: char| is_collapsible_space(ch) && !is_kept(ch));
    white_space.collapses_spaces() && rest.len() < text.len() && !rest.starts_with(is_kept)
}

#[allow(clippy::too_many_arguments)]
fn push_collapsed_text(
    s: &mut InlineScratch,
    raw_text: &str,
    node_id: Option<NodeId>,
    box_id: Option<BoxId>,
    style_id: StyleId,
    white_space: WhiteSpaceMode,
    seen: &mut bool,
    prior_space: &mut bool,
    offset_x: f32,
    offset_y: f32,
    span_owner: Option<NodeId>,
    base: BaselineShift,
    first_line: Option<BoxId>,
    symbol_marker: bool,
) {
    let start = s.collapsed_buf.len();
    let trims = !*seen || *prior_space;
    let (bidi_only, is_ascii) =
        collapse_whitespace_into_ascii_flag(raw_text, white_space, trims, &mut s.collapsed_buf);
    let end = s.collapsed_buf.len();
    let len = end - start;
    if len > 0 {
        *prior_space = white_space.collapses_spaces() && s.collapsed_buf[start..end].ends_with(' ');
        *seen = true;
        if trims && node_id.is_some() && loses_leading_space(raw_text, white_space) {
            s.add_source_offset(u32::try_from(start).unwrap_or(u32::MAX), 1);
        }
    }
    if len > 0 && !bidi_only {
        if let (None, Some(id)) = (node_id, box_id) {
            s.generated_texts
                .push((u32::try_from(start).unwrap_or(u32::MAX), id));
        }
        s.raw.push(Raw::Text(RawText {
            node_id,
            start: u32::try_from(start).unwrap_or(u32::MAX),
            len: u32::try_from(len).unwrap_or(u32::MAX),
            style_id,
            is_ascii,
            offset_x,
            offset_y,
            span_owner,
            base,
            first_line,
            symbol_marker,
        }));
    } else if len > 0 {
        s.raw.push(Raw::Bidi {
            start: u32::try_from(start).unwrap_or(u32::MAX),
            len: u32::try_from(len).unwrap_or(u32::MAX),
            style_id,
        });
    } else {
        s.collapsed_buf.truncate(start);
    }
}

/// Collect the nodes on `dom_stack` and all that is in them.
fn collect_direct_dom(
    ctx: &mut LayoutCtx<'_>,
    doc: &wave_dom::Document,
    basis: f32,
    block_basis: Option<f32>,
    mode: WritingMode,
    quirks: bool,
    s: &mut InlineScratch,
) {
    let boxes = ctx.boxes;
    let (mut seen, mut prior_space) = (false, false);
    while let Some(visit) = s.dom_stack.pop() {
        let (nid, parent_style, off_x, off_y, base) = match visit {
            DomVisit::Exit(edge, close, style_id) => {
                push_bidi_close(s, close, style_id);
                s.raw.push(Raw::Edge(edge, false));
                continue;
            }
            DomVisit::Enter(nid, parent, x, y, base) => (nid, parent, x, y, base),
        };
        let Some(links) = doc.links(nid) else {
            continue;
        };
        let el = (links.kind == NodeKind::Element)
            .then(|| doc.element(nid))
            .flatten();
        let tag = el.map(|el| doc.tag_name(el));
        let is_break = tag.is_some_and(|tag| &**tag == "br");
        if !is_break {
            first_line_break_before(s, u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX));
        }
        match links.kind {
            NodeKind::Text => {
                if let Some(raw_text) = doc.text(nid) {
                    let original_style = dom_inline_text_style(boxes, s, parent_style);
                    let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                    let text_style = first_line_style_at(ctx, s, Some(nid), original_style, offset);
                    let white_space = style_by_id(boxes, &s.dom_styles, text_style).white_space;
                    let first_line = first_line_marker(s, offset);
                    let start = s.collapsed_buf.len();
                    push_collapsed_text(
                        s,
                        raw_text,
                        Some(nid),
                        None,
                        text_style,
                        white_space,
                        &mut seen,
                        &mut prior_space,
                        off_x,
                        off_y,
                        None,
                        base,
                        first_line,
                        false,
                    );
                    split_first_line_text(s, original_style, start);
                }
            }
            NodeKind::Element => {
                let sid = resolve_dom_style(ctx, s, nid).unwrap_or(parent_style);
                if tag.is_some_and(|tag| &**tag == "br") {
                    first_line_note_break(
                        s,
                        u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX),
                    );
                    push_break(s, sid, Some(nid));
                    seen = false;
                    prior_space = false;
                    continue;
                }
                let st = style_by_id(boxes, &s.dom_styles, sid);
                let display = st.display;
                if display == DisplayMode::None
                    || el.is_some_and(|el| crate::box_builder::is_unused_embed(doc, nid, el))
                {
                    continue;
                }
                if matches!(st.position, PositionKind::Absolute | PositionKind::Fixed) {
                    continue;
                }
                if tag.is_some_and(|tag| &**tag == "wbr") {
                    push_break_chance(s);
                    continue;
                }
                let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                let sid = if display == DisplayMode::Inline {
                    first_line_style_at(ctx, s, Some(nid), sid, offset)
                } else {
                    sid
                };
                s.size_use.basis |= uses_basis(style_by_id(boxes, &s.dom_styles, sid));
                let is_li = tag.is_some_and(|tag| &**tag == "li");
                let (display, direction, rx, ry, base, start, end, skip_edges) = {
                    let st = style_by_id(boxes, &s.dom_styles, sid);
                    let metrics = style_font_metrics(&ctx.text.fonts, st);
                    let (rx, ry) = relative_inline_offset(st, basis, block_basis);
                    let (rx, ry) = if mode.is_vertical() {
                        (ry, rx)
                    } else {
                        (rx, ry)
                    };
                    let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                    let skip = is_li && !st.has_inline_edges();
                    let mut extents = leading_extents(&metrics, st);
                    if s.central_baseline {
                        let (over, under) = central_split(extents.over, extents.under);
                        extents.over = over;
                        extents.under = under;
                    }
                    let base = s.alignment.child(base, st.vertical_align, extents, || {
                        parent_metrics(
                            &ctx.text.fonts,
                            style_by_id(boxes, &s.dom_styles, parent_style),
                        )
                    });
                    let central = s.central_baseline;
                    // An alt-text image is a line box: its height follows line-height.
                    let line_box_height = el.is_some_and(|el| el.ns().is_html())
                        && tag.is_some_and(|tag| &**tag == "img");
                    let trimmed = crate::fc::text_box::inline_box_metrics(&ctx.text.fonts, st);
                    let (edge_ascent, edge_descent) = if line_box_height {
                        (extents.over, extents.under)
                    } else if let Some((over, under)) = trimmed {
                        (over, under)
                    } else {
                        (metrics.ascent, metrics.descent)
                    };
                    let edge_central = central && trimmed.is_none();
                    let plain = inline_is_plain(ctx, Some(nid), st);
                    let stand_in = inline_needs_stand_in(ctx, Some(nid), st, plain);
                    let counts_up = child_counts_up(
                        &ctx.text.fonts,
                        Some(nid),
                        st,
                        Some(style_by_id(boxes, &s.dom_styles, parent_style)),
                        quirks,
                    );
                    let (start, end) = inline_edges(
                        Some(nid),
                        st,
                        basis,
                        cur_x,
                        cur_y,
                        edge_ascent,
                        edge_descent,
                        edge_central,
                    );
                    let start = Edge {
                        extents,
                        base,
                        plain,
                        stand_in,
                        counts_up,
                        ..start
                    };
                    let end = Edge {
                        extents,
                        base,
                        plain,
                        stand_in,
                        counts_up,
                        ..end
                    };
                    (st.display, st.direction, rx, ry, base, start, end, skip)
                };
                let _ = display;
                let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                if !skip_edges {
                    let (open, close) = inline_bidi_wrap(Some(doc), Some(nid), direction);
                    s.raw.push(Raw::Edge(start, true));
                    s.dom_stack.push(DomVisit::Exit(end, close, sid));
                    push_bidi_open(s, open, sid);
                }
                push_dom_children_rev(doc, nid, sid, cur_x, cur_y, base, s);
            }
            NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
            NodeKind::Document | NodeKind::ShadowRoot => {}
        }
    }
}

pub(super) fn resolve_dom_style(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    nid: NodeId,
) -> Option<StyleId> {
    let doc = ctx.doc?;
    let boxes = ctx.boxes;
    let prepared = &mut ctx.cache.prepared;
    doc.with_computed_style(nid, |cv| {
        let key = cv as *const _ as usize;
        if let Some(id) = prepared.computed_style(key) {
            return Some(id);
        }
        if let Some(&id) = s.dom_styles_by_computed.get(&key) {
            return Some(id);
        }
        let existing = boxes.style_id_for_computed(key);
        let mut equal = false;
        let id = BoxStyle::with_extracted(cv, |style| {
            if let Some(id) = existing.filter(|&id| boxes.style_by_id(id) == style) {
                equal = true;
                return id;
            }
            s.push_dom_style(boxes, style.clone())
        });
        if equal {
            prepared.remember_computed_style(key, id);
        }
        s.dom_styles_by_computed.insert(key, id);
        Some(id)
    })
    .flatten()
}

fn dom_inline_text_style(boxes: &BoxTree, s: &mut InlineScratch, base_style: StyleId) -> StyleId {
    let base = style_by_id(boxes, &s.dom_styles, base_style);
    if base.display == DisplayMode::Inline
        && base.position == PositionKind::Static
        && base.float == FloatSide::None
    {
        return base_style;
    }
    if let Some((_, id)) = s
        .dom_text_styles
        .iter()
        .find(|(base, _)| *base == base_style)
    {
        return *id;
    }
    let mut cloned = base.clone();
    cloned.display = DisplayMode::Inline;
    cloned.position = PositionKind::Static;
    cloned.float = FloatSide::None;
    cloned.vertical_align = VerticalAlign::Baseline;
    let text_box = cloned.text_box().without_trim();
    cloned.keep_inherited_rare();
    cloned.set_text_box(text_box);
    let id = s.push_dom_style(boxes, cloned);
    s.dom_text_styles.push((base_style, id));
    id
}

fn push_dom_children_rev(
    doc: &wave_dom::Document,
    parent: NodeId,
    style: StyleId,
    off_x: f32,
    off_y: f32,
    base: BaselineShift,
    s: &mut InlineScratch,
) {
    s.dom_child_buf.clear();
    for_each_flat_child(doc, parent, |child| s.dom_child_buf.push(child));
    for &cid in s.dom_child_buf.iter().rev() {
        s.dom_stack
            .push(DomVisit::Enter(cid, style, off_x, off_y, base));
    }
}
