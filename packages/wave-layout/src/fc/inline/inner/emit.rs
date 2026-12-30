// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Visual item emission, spans and line out-of-flow handling.

use crate::box_tree::BoxTree;
use crate::BoxId;
use crate::context::OofStaticPosition;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LineItem};
use crate::geometry::{Direction, LogicalPoint, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::BoxStyle;
use super::{
    ActiveSpan, Atomic, Edge, Edges, FIT_SLACK, Item, NodeId, Part, Plan, RelativeOwner,
    style_by_id, TextAtom, Visual, VisualItem,
};
use super::bidi::mark_seen;
use super::ellipsis::ShownGlyphs;
use super::fonts::style_font_metrics;
use super::geometry::{
    block_baseline, block_shift, central_split, inline_start_is_high, padding, physical_inline_rect,
};
use super::justify;
use super::scratch::InlineScratch;
use super::super::baseline::{BaselineShift, BoxExtents};
use wave_text::bidi_segment::visual_reorder_levels_into;
use wave_text::shape::{ShapedGlyph, ShapedRun};

pub(super) fn visual_item_extent(
    s: &InlineScratch,
    entry: VisualItem,
    cursor: f32,
    mode: WritingMode,
) -> Option<(Option<NodeId>, f32, f32, f32)> {
    match entry.item {
        Visual::Text(item, part_idx) => {
            let Some(Item::Text(text)) = s.items.get(item) else {
                return None;
            };
            let part = text.parts(&s.parts_pool).get(part_idx)?;
            if part.bidi_only {
                return None;
            }
            let shift = part.offset_x;
            Some((
                part.span_owner,
                shift,
                cursor + shift,
                cursor + shift + entry.width,
            ))
        }
        Visual::Edge(item) => {
            let Some(Item::Edge(index)) = s.items.get(item).copied() else {
                return None;
            };
            let edge = s.edges_pool.get(index as usize)?;
            let margin_first = if mode == WritingMode::SidewaysLr {
                !edge.is_line_left()
            } else {
                edge.is_line_left()
            };
            let (x0, x1) = if margin_first {
                (
                    cursor + edge.margin + edge.offset_x,
                    cursor + entry.width + edge.offset_x,
                )
            } else {
                (
                    cursor + edge.offset_x,
                    cursor + (entry.width - edge.margin).max(0.0) + edge.offset_x,
                )
            };
            let owner = edge
                .node_id
                .filter(|node| s.relative_owners.contains_key(node));
            Some((owner, edge.offset_x, x0, x1))
        }
        Visual::Atomic(item) => {
            let Some(Item::Atomic(index)) = s.items.get(item).copied() else {
                return None;
            };
            let atom = s.atomics_pool.get(index as usize)?;
            let start = cursor + atom.cursor_margin(mode) + atom.offset_x;
            Some((atom.span_owner, atom.offset_x, start, start + atom.inline))
        }
    }
}

/// Exclude an edge's border: containing blocks are padding boxes, decorations are border boxes.
pub(super) fn inside_edge_border(
    s: &InlineScratch,
    entry: VisualItem,
    x0: f32,
    x1: f32,
) -> (f32, f32) {
    let Visual::Edge(item) = entry.item else {
        return (x0, x1);
    };
    let Some(Item::Edge(index)) = s.items.get(item) else {
        return (x0, x1);
    };
    let Some(edge) = s.edges_pool.get(*index as usize) else {
        return (x0, x1);
    };
    if edge.is_line_left() {
        (x0 + edge.border, x1)
    } else {
        (x0, x1 - edge.border)
    }
}

pub(super) fn record_item_extent(
    s: &mut InlineScratch,
    plan: Plan,
    entry: VisualItem,
    x0: f32,
    x1: f32,
) {
    let item = match entry.item {
        Visual::Text(item, _) | Visual::Edge(item) | Visual::Atomic(item) => item,
    };
    let Some(offset) = item.checked_sub(plan.start) else {
        return;
    };
    let Some(slot) = s.item_extents.get_mut(offset) else {
        return;
    };
    slot.0 = slot.0.min(x0);
    slot.1 = slot.1.max(x1);
}

pub(super) fn record_relative_line_extent(s: &mut InlineScratch, owner: NodeId, x0: f32, x1: f32) {
    let Some(state) = s.relative_owners.get_mut(&owner) else {
        return;
    };
    if state.line.is_none() {
        s.relative_line_owners.push(owner);
    }
    let (min_x, max_x) = state.line.unwrap_or((x0, x1));
    state.line = Some((min_x.min(x0), max_x.max(x1)));
}

pub(super) fn record_relative_fragments(
    s: &mut InlineScratch,
    boxes: &BoxTree,
    fonts: &wave_text::fonts::FontRegistry,
    block: f32,
    line_ascent: f32,
    line_descent: f32,
    container: PhysicalSize,
    style: &BoxStyle,
) {
    for owner in s.relative_line_owners.drain(..) {
        let Some(state) = s.relative_owners.get_mut(&owner) else {
            continue;
        };
        let Some((min_x, max_x)) = state.line.take() else {
            continue;
        };
        let (mut ascent, mut descent, pad) = {
            let st = style_by_id(boxes, &s.dom_styles, state.style_id);
            let fm = style_font_metrics(fonts, st);
            let basis = if style.writing_mode.is_vertical() {
                container.height
            } else {
                container.width
            };
            let (a, d) = if style.uses_central_baseline() {
                central_split(fm.ascent, fm.descent)
            } else {
                (fm.ascent, fm.descent)
            };
            (a, d, padding(st, Some(basis)))
        };
        let pad_log = pad.to_logical(style.writing_mode, style.direction);
        let pb_over = block_baseline(style.writing_mode, pad_log.block_start, pad_log.block_end);
        let pb_under = block_baseline(style.writing_mode, pad_log.block_end, pad_log.block_start);
        ascent += pb_over;
        descent += pb_under;
        let shift = s.alignment.resolve(state.base);
        let baseline = block
            + block_baseline(style.writing_mode, line_ascent, line_descent)
            + block_shift(style.writing_mode, shift)
            + state.offset_y;
        let edge = block_baseline(style.writing_mode, ascent, descent);
        let start = baseline - edge;
        let size = (ascent + descent).max(0.0);
        let inline_len = (max_x - min_x).max(0.0);
        if style.writing_mode.is_vertical() {
            let x = if style.writing_mode.starts_right() {
                container.width - start - size
            } else {
                start
            };
            state.add_fragment(PhysicalRect {
                x,
                y: min_x,
                width: size,
                height: inline_len,
            });
        } else {
            state.add_fragment(PhysicalRect {
                x: min_x,
                y: start,
                width: inline_len,
                height: size,
            });
        }
    }
}

pub(super) fn relative_cb_rect(
    owner: &RelativeOwner,
    direction: Direction,
    mode: WritingMode,
) -> Option<PhysicalRect> {
    let (first, last) = owner.ends?;
    let ((x0, y0), (x1, y1)) = (owner.min, owner.max);
    if mode.is_vertical() {
        let (top, bottom) = if direction == Direction::Rtl {
            (last.y, first.y + first.height)
        } else {
            (first.y, last.y + last.height)
        };
        return Some(PhysicalRect {
            x: x0,
            y: top.min(bottom),
            width: (x1 - x0).max(0.0),
            height: (bottom - top).max(0.0),
        });
    }
    let (left, right) = if direction == Direction::Rtl {
        (last.x, first.x + first.width)
    } else {
        (first.x, last.x + last.width)
    };
    Some(PhysicalRect {
        x: left,
        y: y0,
        width: (right - left).max(0.0),
        height: (y1 - y0).max(0.0),
    })
}

/// Extend the innermost open span; children fold their extents up when they close.
fn absorb_span_extents_top(spans: &mut [ActiveSpan], x0: f32, x1: f32) {
    if let Some(span) = spans.last_mut() {
        span.min_x = span.min_x.min(x0);
        span.max_x = span.max_x.max(x1);
    }
}

/// Fold a closed or line-ending span's horizontal extents into its parent span.
fn fold_span_extents_up(spans: &mut [ActiveSpan], index: usize, min_x: f32, max_x: f32) {
    let Some(parent) = index
        .checked_sub(1)
        .and_then(|parent| spans.get_mut(parent))
    else {
        return;
    };
    parent.min_x = parent.min_x.min(min_x);
    parent.max_x = parent.max_x.max(max_x);
}

/// Block-axis range of a span's own padding, border and font box on this line.
pub(super) fn span_own_range(
    span: &ActiveSpan,
    block: f32,
    line_ascent: f32,
    line_descent: f32,
    mode: WritingMode,
) -> (f32, f32) {
    let baseline = block
        + block_baseline(mode, line_ascent, line_descent)
        + block_shift(mode, span.shift)
        + span.offset_y;
    let top = baseline - block_baseline(mode, span.ascent, span.descent);
    (top, top + (span.ascent + span.descent).max(0.0))
}

/// The range a span reports: a plain span reports the union with its children's border boxes, and
/// any other span only its own box. A span for which that differs is noted in `wide`.
pub(super) fn span_report_range(
    wide: &mut Vec<NodeId>,
    span: &ActiveSpan,
    block: f32,
    line_ascent: f32,
    line_descent: f32,
    mode: WritingMode,
) -> (f32, f32) {
    let own = span_own_range(span, block, line_ascent, line_descent, mode);
    let joined = if span.union_ok {
        (span.top, span.bottom)
    } else {
        own
    };
    if joined != own {
        wide.extend(span.node);
    }
    if span.plain {
        joined
    } else {
        own
    }
}

/// Close span `span` into its parent span on this line: a child that counts widens the parent's
/// rect, and one that does not keeps the parent from reporting any union at all. The inline axis
/// needs no push, since the parent already took in the child's edges; its relative offset leaves
/// the boxes around it unmoved.
pub(super) fn push_span_up(
    spans: &mut [ActiveSpan],
    index: usize,
    span: &ActiveSpan,
    range: (f32, f32),
) {
    let Some(parent) = index
        .checked_sub(1)
        .and_then(|parent| spans.get_mut(parent))
    else {
        return;
    };
    if span.counts_up {
        parent.top = parent.top.min(range.0);
        parent.bottom = parent.bottom.max(range.1);
    } else if span.node.is_some() || span.has_margin {
        parent.union_ok = false;
    }
}

pub(super) fn apply_line_span_decorations(
    s: &mut InlineScratch,
    plan: Plan,
    block: f32,
    line_ascent: f32,
    line_descent: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    ellipsis: Option<(f32, f32)>,
) {
    let mode = style.writing_mode;
    // A line with no open span and no edge item has nothing to decorate.
    let has_edge = s
        .items
        .get(plan.start..plan.end)
        .is_some_and(|items| items.iter().any(|item| matches!(item, Item::Edge(_))));
    if s.active_spans.is_empty() && !has_edge {
        return;
    }
    // A span that continues from the previous line starts this one with its own box alone.
    for span in &mut s.active_spans {
        span.shift = s.alignment.resolve(span.base);
        (span.top, span.bottom) = span_own_range(span, block, line_ascent, line_descent, mode);
        span.union_ok = true;
    }
    // Clone edges open at the start of this line stack outside each other.
    let mut start_sum = 0.0f32;
    for span in s.active_spans.iter_mut().rev() {
        if span.clone {
            start_sum += span.clone_start;
        }
        span.carried_start = start_sum;
    }
    for index in 0..plan.end.saturating_sub(plan.start) {
        let (x0, x1) = s.item_extents[index];
        if x0 > x1 {
            continue;
        }
        match s.items.get(plan.start + index).copied() {
            Some(Item::Edge(index))
                if s.edges_pool
                    .get(index as usize)
                    .is_some_and(|edge| edge.start) =>
            {
                let Some(edge) = s.edges_pool.get(index as usize).copied() else {
                    continue;
                };
                absorb_span_extents_top(&mut s.active_spans, x0, x1);
                let mut span = ActiveSpan {
                    node: edge.node_id,
                    generated_by: edge.generated_by,
                    min_x: x0,
                    max_x: x1,
                    opacity: edge.opacity,
                    offset_x: edge.offset_x,
                    offset_y: edge.offset_y,
                    ascent: edge.ascent,
                    descent: edge.descent,
                    base: edge.base,
                    shift: s.alignment.resolve(edge.base),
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
                (span.top, span.bottom) =
                    span_own_range(&span, block, line_ascent, line_descent, mode);
                s.active_spans.push(span);
            }
            Some(Item::Edge(index)) => {
                let Some(edge) = s.edges_pool.get(index as usize).copied() else {
                    continue;
                };
                absorb_span_extents_top(&mut s.active_spans, x0, x1);
                let is_own = |span: &ActiveSpan| {
                    span.node == edge.node_id && span.generated_by == edge.generated_by
                };
                let Some(pos) = s.active_spans.iter().rposition(is_own) else {
                    continue;
                };
                // A span still open inside this one has not passed its extents up yet.
                for inner in (pos + 1..s.active_spans.len()).rev() {
                    let raw = s.active_spans[inner];
                    fold_span_extents_up(&mut s.active_spans, inner, raw.min_x, raw.max_x);
                }
                let mut span = s.active_spans.remove(pos);
                fold_span_extents_up(&mut s.active_spans, pos, span.min_x, span.max_x);
                if span.clone && span.carried {
                    span.min_x -= span.carried_start;
                }
                if let Some((advance, at)) = ellipsis {
                    if span.plain && (span.max_x - at).abs() <= FIT_SLACK {
                        span.max_x += advance;
                    }
                }
                let range = span_report_range(
                    &mut s.wide_spans,
                    &span,
                    block,
                    line_ascent,
                    line_descent,
                    mode,
                );
                push_span_up(&mut s.active_spans, pos, &span, range);
                emit_span_decoration(s, span, range, container, style, edge.cut_end);
            }
            _ => absorb_span_extents_top(&mut s.active_spans, x0, x1),
        }
    }
    let mut end_sum = 0.0f32;
    for span in s.active_spans.iter_mut().rev() {
        if span.clone {
            end_sum += span.clone_end;
        }
        span.carried_end = end_sum;
    }
    for index in (0..s.active_spans.len()).rev() {
        let raw = s.active_spans[index];
        fold_span_extents_up(&mut s.active_spans, index, raw.min_x, raw.max_x);
        let mut span = raw;
        if span.max_x < span.min_x {
            continue;
        }
        if span.clone && span.carried {
            span.min_x -= span.carried_start;
        }
        if let Some((advance, at)) = ellipsis {
            if span.plain && (span.max_x - at).abs() <= FIT_SLACK {
                span.max_x += advance;
            }
        }
        if span.clone {
            span.max_x += span.carried_end;
        }
        let width = (span.max_x - span.min_x).max(0.0);
        let range = span_report_range(
            &mut s.wide_spans,
            &span,
            block,
            line_ascent,
            line_descent,
            mode,
        );
        push_span_up(&mut s.active_spans, index, &span, range);
        emit_span_decoration(s, span, range, container, style, true);
        s.active_spans[index].cut_start = true;
        s.active_spans[index].carried = true;
        s.active_spans[index].before += width;
    }
}

fn emit_span_decoration(
    s: &mut InlineScratch,
    span: ActiveSpan,
    range: (f32, f32),
    container: PhysicalSize,
    style: &BoxStyle,
    cut_end: bool,
) {
    let x = span.min_x + span.offset_x;
    let width = (span.max_x - span.min_x).max(0.0);
    let rect = physical_inline_rect(
        x,
        range.0,
        width,
        (range.1 - range.0).max(0.0),
        container,
        style.writing_mode,
        style.direction,
    );
    s.line_items.push(LineItem::InlineBoxDecoration {
        node_id: span.node,
        generated_by: span.generated_by,
        rect,
        margin_offset_x: 0.0,
        opacity: span.opacity,
        cut_start: span.cut_start,
        cut_end,
        before: span.before,
        stand_in: span.stand_in,
    });
    if let Some(node_id) = span.node {
        mark_seen(s, node_id);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_text_visual(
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
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
    shown: Option<ShownGlyphs>,
) {
    let Some(Item::Text(atom)) = s.items.get(item) else {
        return;
    };
    let part = &atom.parts(&s.parts_pool)[part_idx];
    if part.hidden && part.node_id.is_none() {
        return;
    }
    if part.bidi_only {
        return;
    }
    let shift = s.alignment.resolve(part.base);
    let start = usize::try_from(part.run.glyph_start).unwrap_or(0);
    let end = start.saturating_add(part.run.glyph_len as usize);
    let src = s.shaped.glyphs.get(start..end).unwrap_or(&[]);
    let src = shown.map_or(src, |glyphs| {
        src.get(glyphs.first..glyphs.first + glyphs.count)
            .unwrap_or(src)
    });
    let needs_mut = part.tab.is_some()
        || (entry.trim_trailing && part.trailing_len > 0)
        || entry.extra > 0.0
        || shift != 0.0
        || part.offset_y != 0.0;
    let (glyph_start, glyph_len) = if !needs_mut {
        ctx.fragments.push_shaped_glyphs(src, part.run.is_vertical)
    } else {
        s.glyph_tmp.clear();
        s.glyph_tmp.extend_from_slice(src);
        if part.tab.is_some() {
            set_tab_advance(&mut s.glyph_tmp, entry.width, part.run.is_vertical);
        }
        if entry.trim_trailing && part.trailing_len > 0 {
            trim_glyphs(
                &mut s.glyph_tmp,
                part.trailing_start,
                part.trailing_len,
                part.run.is_vertical,
            );
        }
        if entry.extra > 0.0 {
            let gaps = justify::range_of(&s.gaps, (item, Some(part_idx)));
            justify::widen(&mut s.glyph_tmp, &s.gaps[gaps], &part.run, entry.extra);
        }
        if part.offset_y != 0.0 {
            if part.run.is_vertical {
                // Glyphs are turned a quarter clockwise, so their y axis points to the left.
                for glyph in &mut s.glyph_tmp {
                    glyph.y_offset -= part.offset_y;
                }
            } else {
                for glyph in &mut s.glyph_tmp {
                    glyph.y_offset += part.offset_y;
                }
            }
        }
        if shift != 0.0 {
            shift_glyphs(&mut s.glyph_tmp, shift, style.writing_mode);
        }
        let sum: f32 = s
            .glyph_tmp
            .iter()
            .map(|g| {
                if part.run.is_vertical {
                    g.y_advance
                } else {
                    g.x_advance
                }
            })
            .sum();
        let delta = entry.width - sum + 1e-4;
        if let Some(last) = s.glyph_tmp.last_mut() {
            if part.run.is_vertical {
                last.y_advance += delta;
            } else {
                last.x_advance += delta;
            }
        }
        ctx.fragments
            .push_shaped_glyphs(&s.glyph_tmp, part.run.is_vertical)
    };
    let line_block_baseline = block_baseline(style.writing_mode, line_ascent, line_descent);
    let (over, under) = if style.uses_central_baseline() {
        central_split(part.ascent, part.descent)
    } else {
        (part.ascent, part.descent)
    };
    let block_edge = block_baseline(style.writing_mode, over, under);
    let item_block =
        block + part.offset_y + line_block_baseline + block_shift(style.writing_mode, shift)
            - block_edge;
    let rect = physical_inline_rect(
        cursor + part.offset_x,
        item_block,
        entry.width,
        line_height,
        container,
        style.writing_mode,
        style.direction,
    );
    let can_merge = allow_merge
        && part.offset_x == 0.0
        && part.offset_y == 0.0
        && shift == 0.0
        && !part.soft_hyphen;
    let mut run = part.run;
    let node_id = part.node_id;
    let generated_by = s.generated_text_box(part).or(part.first_line);
    let source_offset = s.source_offset(part.text_base);
    if let Some(node_id) = node_id {
        mark_seen(s, node_id);
    }
    if source_offset > 0 {
        ctx.fragments
            .shift_glyph_clusters(glyph_start, glyph_len, source_offset);
        run.source_start = run.source_start.saturating_add(source_offset);
        run.source_end = run.source_end.saturating_add(source_offset);
    }
    if !(can_merge
        && coalesce_text_run(
            ctx.fragments,
            &mut s.line_items,
            &run,
            node_id,
            generated_by,
            glyph_start,
            glyph_len,
            rect,
            entry.width,
        ))
    {
        s.line_items.push(LineItem::TextRun {
            node_id,
            generated_by,
            font_id: run.font_id,
            font_size_px: run.font_size_px,
            glyph_start,
            glyph_len,
            source_start: run.source_start,
            source_end: run.source_end,
            x: rect.x,
            y: rect.y,
            width: entry.width,
            is_rtl: run.is_rtl,
            is_vertical: run.is_vertical,
        });
    }
}
/// Leave an empty run where a line ends in a `<br>` or a kept newline. It draws nothing, but both
/// have a rect there that no glyph could give.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_newline(
    s: &mut InlineScratch,
    plan: Plan,
    end: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
) {
    let last = plan
        .end
        .checked_sub(1)
        .and_then(|last| s.items.get(last))
        .copied();
    let Some(Item::Text(TextAtom {
        newline: Some((node_id, source)),
        break_metrics: (over, under),
        ..
    })) = last
    else {
        return;
    };
    let mode = style.writing_mode;
    let (over, under) = if style.uses_central_baseline() {
        central_split(over, under)
    } else {
        (over, under)
    };
    let item_block =
        block + block_baseline(mode, line_ascent, line_descent) - block_baseline(mode, over, under);
    let rect = physical_inline_rect(
        end,
        item_block,
        0.0,
        line_height,
        container,
        mode,
        style.direction,
    );
    mark_seen(s, node_id);
    s.line_items.push(LineItem::TextRun {
        node_id: Some(node_id),
        generated_by: None,
        font_id: u32::MAX,
        font_size_px: 0.0,
        glyph_start: 0,
        glyph_len: 0,
        source_start: source,
        source_end: source.saturating_add(1),
        x: rect.x,
        y: rect.y,
        width: 0.0,
        is_rtl: false,
        is_vertical: mode.is_vertical(),
    });
}
fn shift_glyphs(glyphs: &mut [ShapedGlyph], shift: f32, mode: WritingMode) {
    let vertical = mode.is_vertical();
    let sign = if vertical && !mode.over_is_right() {
        -1.0
    } else {
        1.0
    };
    for glyph in glyphs {
        if vertical {
            glyph.y_offset += shift * sign;
        } else {
            glyph.y_offset += shift;
        }
    }
}
fn coalesce_text_run(
    fragments: &mut FragmentTree,
    items: &mut [LineItem],
    run: &ShapedRun,
    node_id: Option<NodeId>,
    generated: Option<BoxId>,
    glyph_start: u32,
    glyph_len: u32,
    rect: PhysicalRect,
    width: f32,
) -> bool {
    if run.is_rtl {
        return false;
    }
    let Some(LineItem::TextRun {
        node_id: prev_node,
        generated_by,
        font_id,
        font_size_px,
        glyph_start: prev_start,
        glyph_len: prev_len,
        source_end,
        x,
        y,
        width: prev_width,
        is_rtl,
        is_vertical,
        ..
    }) = items.last_mut()
    else {
        return false;
    };
    if *is_rtl || *is_vertical != run.is_vertical {
        return false;
    }
    if *prev_node != node_id
        || *generated_by != generated
        || *font_id != run.font_id
        || font_size_px.to_bits() != run.font_size_px.to_bits()
    {
        return false;
    }
    if *source_end > run.source_start {
        return false;
    }
    let aligned = if run.is_vertical {
        x.to_bits() == rect.x.to_bits() && (*y + *prev_width - rect.y).abs() < 1e-3
    } else {
        y.to_bits() == rect.y.to_bits() && (*x + *prev_width - rect.x).abs() < 1e-3
    };
    if !aligned {
        return false;
    }
    let Some(start) = fragments.join_glyphs((*prev_start, *prev_len), (glyph_start, glyph_len))
    else {
        return false;
    };
    *prev_start = start;
    *prev_len = prev_len.saturating_add(glyph_len);
    *prev_width += width;
    *source_end = run.source_end;
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_atomic_visual(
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
    let Some(Item::Atomic(index)) = s.items.get(item).copied() else {
        return;
    };
    let Some(atom) = s.atomics_pool.get(index as usize).copied() else {
        return;
    };
    let rect = physical_inline_rect(
        cursor,
        block,
        atom.inline,
        atom.block,
        container,
        style.writing_mode,
        style.direction,
    );
    let Some(id) = atom.fragment else { return };
    if let Some(fragment) = ctx.fragments.get_mut(id) {
        fragment.border_rect.x = rect.x;
        fragment.border_rect.y = rect.y;
    }
    s.children.push(id);
    *scroll = PhysicalSize {
        width: scroll.width.max(rect.x + rect.width),
        height: scroll.height.max(rect.y + rect.height),
    };
    if retain_lines {
        s.line_items.push(LineItem::AtomicBox {
            fragment_id: id,
            x: rect.x,
            y: rect.y,
        });
    }
}

impl Atomic {
    #[inline]
    pub(super) fn over_under(&self, mode: WritingMode) -> (f32, f32) {
        if mode.block_start_is_over() {
            (
                self.margin_before + self.baseline,
                self.block + self.margin_after - self.baseline,
            )
        } else {
            (
                self.block + self.margin_after - self.baseline,
                self.margin_before + self.baseline,
            )
        }
    }
    /// The part of the line that no annotation may use. It is as tall as the padding box, but it
    /// starts where the margin box does, so an annotation of the next line may use the rest.
    pub(super) fn filled(&self, mode: WritingMode) -> (f32, f32) {
        let border = if mode.is_vertical() {
            self.border.left + self.border.right
        } else {
            self.border.top + self.border.bottom
        };
        let free = border + self.margin_before + self.margin_after;
        let (over, under) = self.over_under(mode);
        if mode.block_start_is_over() {
            (over, under - free)
        } else {
            (over - free, under)
        }
    }
    // The line cursor moves from the physical left or top in every direction and writing mode, so
    // the margin it meets first depends on neither the box's bidi level nor its own direction.
    #[inline]
    pub(super) fn cursor_margin(&self, mode: WritingMode) -> f32 {
        if mode.is_vertical() {
            self.margin.top
        } else {
            self.margin.left
        }
    }
    pub(super) fn shift(&self, mode: WritingMode) -> BaselineShift {
        let (over, under) = self.over_under(mode);
        let extents = BoxExtents {
            over,
            under,
            line_height: self.line_height,
        };
        self.base.child(self.valign, extents, || self.parent)
    }
}

fn line_item_level(
    item: &Item,
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
    last: bool,
) -> Option<u8> {
    match item {
        Item::Text(text) => {
            let parts = text.parts(pool);
            let found = if last {
                parts.iter().rev().find(|part| !part.bidi_only)
            } else {
                parts.iter().find(|part| !part.bidi_only)
            };
            found.map(|part| part.level)
        }
        Item::Atomic(index) => atomics.get(*index as usize).map(|atom| atom.level),
        Item::Edge(index) => edges.get(*index as usize).map(|edge| edge.level),
        _ => None,
    }
}
fn resolved_oof_level(before: Option<u8>, after: Option<u8>, base: u8) -> u8 {
    match (before, after) {
        (Some(a), Some(b)) if a % 2 == b % 2 => a.min(b),
        _ => base,
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_line_oofs(
    s: &mut InlineScratch,
    boxes: &BoxTree,
    plan: Plan,
    origin: f32,
    block: f32,
    line_height: f32,
    edges: Edges,
    container: PhysicalSize,
    mode: WritingMode,
    dir: Direction,
    (trims, share): (bool, f32),
) {
    let count = plan.end.saturating_sub(plan.start);
    let has_oof = (plan.start..plan.end)
        .any(|i| matches!(s.items.get(i), Some(Item::Oof(..) | Item::OofBlock(..))));
    if !has_oof {
        return;
    }
    let InlineScratch {
        items,
        parts_pool,
        atomics_pool,
        edges_pool,
        gaps,
        oofs,
        oof_levels,
        oof_widths,
        oof_phys,
        oof_before,
        order,
        ..
    } = s;
    let base = u8::from(dir == Direction::Rtl);
    oof_levels.clear();
    oof_levels.reserve(count);
    oof_widths.clear();
    oof_widths.reserve(count);
    oof_phys.clear();
    oof_phys.reserve(count);
    oof_before.clear();
    oof_before.reserve(count);
    let mut used = plan.indent;
    let mut before = None;
    let trailing_from = if trims {
        trailing_only_from(
            items,
            parts_pool,
            atomics_pool,
            edges_pool,
            plan.start,
            plan.end,
        )
    } else {
        plan.end + 1
    };
    for i in plan.start..plan.end {
        match items.get(i).copied() {
            Some(Item::Oof(..) | Item::OofBlock(..)) => {
                oof_levels.push(base);
                oof_widths.push(0.0);
                oof_before.push(before);
            }
            Some(item) => {
                // The space at the end of a line has no width, so a box behind it is where the text
                // ends. Every other space is as wide as justification makes it.
                let ends_line = i + 1 >= trailing_from;
                let hidden = if ends_line { item.trailing() } else { 0.0 };
                let extra = if share > 0.0 {
                    share * justify::count_in_text(gaps, i) as f32
                } else {
                    0.0
                };
                let width = (item.width(used, parts_pool, atomics_pool, edges_pool) - hidden)
                    .max(0.0)
                    + extra;
                used += width;
                oof_levels.push(
                    line_item_level(&item, parts_pool, atomics_pool, edges_pool, false)
                        .unwrap_or(base),
                );
                oof_widths.push(width);
                oof_before.push(None);
                if let Some(level) =
                    line_item_level(&item, parts_pool, atomics_pool, edges_pool, true)
                {
                    before = Some(level);
                }
            }
            None => {
                oof_levels.push(base);
                oof_widths.push(0.0);
                oof_before.push(None);
            }
        }
    }
    let mut after = None;
    for i in (plan.start..plan.end).rev() {
        let vi = i - plan.start;
        match items.get(i).copied() {
            Some(Item::Oof(..) | Item::OofBlock(..)) => {
                oof_levels[vi] = resolved_oof_level(oof_before[vi], after, base);
            }
            Some(item) => {
                if let Some(level) =
                    line_item_level(&item, parts_pool, atomics_pool, edges_pool, false)
                {
                    after = Some(level);
                }
            }
            None => {}
        }
    }
    let container_inline = if mode.is_vertical() {
        container.height
    } else {
        container.width
    };
    let total: f32 = oof_widths.iter().sum();
    let high = inline_start_is_high(mode, dir);
    let mut cursor = if high {
        container_inline - origin - total
    } else {
        origin
    };
    oof_phys.resize(count, None);
    let all_base = oof_levels.iter().all(|&level| level == base);
    if all_base && base % 2 == 0 {
        for vi in 0..count {
            if matches!(items.get(plan.start + vi), Some(Item::Oof(..))) {
                oof_phys[vi] = Some(cursor);
            }
            cursor += oof_widths[vi];
        }
    } else if all_base {
        for vi in (0..count).rev() {
            if matches!(items.get(plan.start + vi), Some(Item::Oof(..))) {
                oof_phys[vi] = Some(cursor);
            }
            cursor += oof_widths[vi];
        }
    } else {
        visual_reorder_levels_into(oof_levels, order);
        for &vi in order.iter() {
            if matches!(items.get(plan.start + vi), Some(Item::Oof(..))) {
                oof_phys[vi] = Some(cursor);
            }
            cursor += oof_widths[vi];
        }
    }
    let mut has_content = false;
    for i in plan.start..plan.end {
        let vi = i - plan.start;
        match items.get(i).copied() {
            Some(Item::Oof(id, fixed, owner, (offset_x, offset_y))) => {
                let Some(p) = oof_phys[vi] else { continue };
                let logical_inline = if high { container_inline - p } else { p };
                let mut pos = OofStaticPosition::at_start(
                    LogicalPoint {
                        inline: logical_inline,
                        block,
                    },
                    container,
                    mode,
                    dir,
                );
                let rtl = oof_levels[vi] % 2 == 1;
                pos.x_end = !mode.is_vertical() && rtl;
                pos.y_end = mode.is_vertical() && rtl;
                if let Some(own) = boxes.style(id) {
                    crate::fc::replaced_oof::align_static(&mut pos, own, mode);
                }
                let (dx, dy) = if mode.is_vertical() {
                    (offset_y, offset_x)
                } else {
                    (offset_x, offset_y)
                };
                pos.x += dx;
                pos.y += dy;
                oofs.push((id, pos, fixed, owner));
            }
            Some(Item::OofBlock(id, fixed, owner, (offset_x, offset_y))) => {
                let block = block + if has_content { line_height } else { 0.0 };
                let mut pos = OofStaticPosition::at_start(
                    LogicalPoint {
                        inline: edges.logical.inline_start,
                        block,
                    },
                    container,
                    mode,
                    dir,
                );
                if let Some(own) = boxes.style(id) {
                    crate::fc::replaced_oof::align_static(&mut pos, own, mode);
                }
                let (dx, dy) = if mode.is_vertical() {
                    (offset_y, offset_x)
                } else {
                    (offset_x, offset_y)
                };
                pos.x += dx;
                pos.y += dy;
                oofs.push((id, pos, fixed, owner));
            }
            Some(item) => {
                has_content |= match item {
                    Item::Text(text) => text.visible,
                    Item::Atomic(_) => true,
                    Item::Edge(index) => edges_pool
                        .get(index as usize)
                        .is_some_and(|edge| !edge.start || edge.width != 0.0),
                    _ => false,
                };
            }
            None => {}
        }
    }
}
fn set_tab_advance(glyphs: &mut [ShapedGlyph], width: f32, vertical: bool) {
    if let Some(glyph) = glyphs.first_mut() {
        if vertical {
            glyph.y_advance = width;
        } else {
            glyph.x_advance = width;
        }
    }
}
/// `glyphs` may end before `start` where an ellipsis cut the run.
fn trim_glyphs(glyphs: &mut [ShapedGlyph], start: u16, len: u16, vertical: bool) {
    let s = (start as usize).min(glyphs.len());
    let e = s.saturating_add(len as usize).min(glyphs.len());
    for glyph in &mut glyphs[s..e] {
        if vertical {
            glyph.y_advance = 0.0;
        } else {
            glyph.x_advance = 0.0;
        }
    }
}
fn is_trailing_only(
    item: Option<&Item>,
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
) -> bool {
    match item {
        Some(
            Item::Edge(_)
            | Item::Oof(..)
            | Item::OofBlock(..)
            | Item::PendingFloat(..)
            | Item::Float(_),
        ) => true,
        Some(item) if item.is_bidi_marker(pool) || item.is_break_chance() => true,
        Some(item) => item.keeps_trailing(item.width(0.0, pool, atomics, edges)),
        None => false,
    }
}
#[inline]
pub(super) fn trailing_only_items(
    items: &[Item],
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
    index: usize,
    end: usize,
) -> bool {
    (index..end).all(|j| is_trailing_only(items.get(j), pool, atomics, edges))
}
fn trailing_only_from(
    items: &[Item],
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
    start: usize,
    end: usize,
) -> usize {
    let mut from = end;
    while from > start && is_trailing_only(items.get(from - 1), pool, atomics, edges) {
        from -= 1;
    }
    from
}
/// `trims`: spaces at the end of the line lose their width. Preserved ones keep it and hang.
/// Each of the gaps in the text takes `share` when the line is justified.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_visuals(
    items: &[Item],
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
    plan: Plan,
    (gaps, share): (&[justify::Gap], f32),
    trims: bool,
    out: &mut Vec<VisualItem>,
) {
    out.clear();
    let mut logical = plan.indent;
    let trailing_from = if trims {
        trailing_only_from(items, pool, atomics, edges, plan.start, plan.end)
    } else {
        plan.end + 1
    };
    for i in plan.start..plan.end {
        match items.get(i) {
            Some(Item::Text(text)) => {
                if text.conditional_hyphen
                    && !(i + 1 == plan.end && (plan.end < items.len() || plan.wrapped))
                {
                    continue;
                }
                for (part_index, part) in text.parts(pool).iter().enumerate() {
                    if part.soft_hyphen
                        && !(i + 1 == plan.end && (plan.end < items.len() || plan.wrapped))
                    {
                        continue;
                    }
                    let trim_trailing =
                        i + 1 >= trailing_from && plan.trailing > 0.0 && part.trailing_width > 0.0;
                    let trimmed = if trim_trailing {
                        part.trailing_width
                    } else {
                        0.0
                    };
                    let extra = if share > 0.0 {
                        justify::range_of(gaps, (i, Some(part_index))).len() as f32 * share
                    } else {
                        0.0
                    };
                    let width = (part.width(logical) - trimmed).max(0.0) + extra;
                    out.push(VisualItem {
                        level: part.level,
                        width,
                        extra,
                        trim_trailing,
                        item: Visual::Text(i, part_index),
                    });
                    // A tab ends where it would without the space that justifies the line.
                    logical += width - extra;
                }
            }
            Some(Item::Edge(index)) => {
                if let Some(edge) = edges.get(*index as usize) {
                    out.push(VisualItem {
                        level: edge.level,
                        width: edge.width,
                        extra: 0.0,
                        trim_trailing: false,
                        item: Visual::Edge(i),
                    });
                    logical += edge.width;
                }
            }
            Some(Item::Atomic(index)) => {
                if let Some(atom) = atomics.get(*index as usize) {
                    let width = atom.inline + atom.margin_start + atom.margin_end;
                    out.push(VisualItem {
                        level: atom.level,
                        width,
                        extra: 0.0,
                        trim_trailing: false,
                        item: Visual::Atomic(i),
                    });
                    logical += width;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    #[derive(Clone, Copy)]
    enum Step { Item(f32, f32), Start(f32, f32), End(f32, f32) }
    fn span(min_x: f32, max_x: f32) -> ActiveSpan {
        ActiveSpan { node: None, generated_by: None, min_x, max_x, opacity: 1.0, offset_x: 0.0, offset_y: 0.0, ascent: 0.0, descent: 0.0, base: BaselineShift::default(), shift: 0.0, cut_start: false, clone: false, clone_start: 0.0, clone_end: 0.0, carried_start: 0.0, carried_end: 0.0, carried: false, before: 0.0, plain: false, stand_in: false, counts_up: false, has_margin: false, union_ok: true, top: 0.0, bottom: 0.0 } }
    fn old_absorb(spans: &mut [ActiveSpan], x0: f32, x1: f32) { for span in spans { span.min_x = span.min_x.min(x0); span.max_x = span.max_x.max(x1); } }
    fn old_line(mut spans: Vec<ActiveSpan>, steps: &[Step]) -> (Vec<ActiveSpan>, Vec<(f32, f32)>) {
        let mut closed = Vec::new();
        for step in steps {
            match *step {
                Step::Item(x0, x1) => old_absorb(&mut spans, x0, x1),
                Step::Start(x0, x1) => { old_absorb(&mut spans, x0, x1); spans.push(span(x0, x1)); }
                Step::End(x0, x1) => {
                    old_absorb(&mut spans, x0, x1);
                    if let Some(span) = spans.pop() { closed.push((span.min_x, span.max_x)); }
                }
            }
        }
        (spans, closed)
    }
    fn new_line(mut spans: Vec<ActiveSpan>, steps: &[Step]) -> (Vec<ActiveSpan>, Vec<(f32, f32)>) {
        let mut closed = Vec::new();
        for step in steps {
            match *step {
                Step::Item(x0, x1) => absorb_span_extents_top(&mut spans, x0, x1),
                Step::Start(x0, x1) => { absorb_span_extents_top(&mut spans, x0, x1); spans.push(span(x0, x1)); }
                Step::End(x0, x1) => {
                    absorb_span_extents_top(&mut spans, x0, x1);
                    if let Some(span) = spans.pop() {
                        let index = spans.len();
                        fold_span_extents_up(&mut spans, index, span.min_x, span.max_x);
                        closed.push((span.min_x, span.max_x));
                    }
                }
            }
        }
        for index in (0..spans.len()).rev() {
            let raw = spans[index];
            fold_span_extents_up(&mut spans, index, raw.min_x, raw.max_x);
        }
        (spans, closed)
    }
    fn extents(spans: &[ActiveSpan]) -> Vec<(f32, f32)> { spans.iter().map(|span| (span.min_x, span.max_x)).collect() }
    fn check_line(spans: &[ActiveSpan], steps: &[Step]) -> Vec<ActiveSpan> {
        let (old_spans, old_closed) = old_line(spans.to_vec(), steps);
        let (new_spans, new_closed) = new_line(spans.to_vec(), steps);
        assert_eq!(old_closed, new_closed);
        assert_eq!(extents(&old_spans), extents(&new_spans));
        new_spans
    }
    #[test]
    fn folded_span_extents_match_absorbing_every_span() {
        let carried = [span(f32::INFINITY, f32::NEG_INFINITY)];
        let mut line = check_line(&carried, &[
            Step::Item(2.0, 5.0), Step::Start(6.0, 8.0), Step::Item(9.0, 10.0), Step::Start(11.0, 11.0),
            Step::End(11.0, 11.0), Step::End(6.0, 8.0), Step::Item(13.0, 14.0),
        ]);
        for span in &mut line { span.min_x = f32::INFINITY; span.max_x = f32::NEG_INFINITY; }
        let closed = check_line(&line, &[
            Step::Item(1.0, 3.0), Step::Start(4.0, 5.0), Step::Item(6.0, 7.0), Step::End(4.0, 5.0),
            Step::End(0.0, 20.0),
        ]);
        assert!(closed.is_empty());
        let empty = check_line(&carried, &[]);
        assert_eq!(extents(&empty), vec![(f32::INFINITY, f32::NEG_INFINITY)]);
    }
}
