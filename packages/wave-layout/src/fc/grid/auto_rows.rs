// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Trial layouts and automatic row heights for grid items.

use std::cell::Cell;

use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, SubgridTracks};
use crate::fc::align::effective;
use crate::fc::block::{ratio_block_from_inline, ratio_border_box};
use crate::fc::keyword_limits::has_block_limits;
use crate::fc::probe::Trial;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, LogicalSize, WritingMode};
use crate::sort::{sort_keyed, stable_by};
use crate::style_extract::{
    AlignValue, BoxStyle, GridTrackList, LengthPct, LengthPctAuto, PositionKind,
};
use crate::BoxId;

use super::{
    add, alignment_replaced, auto_count, axis_max, axis_min, axis_value, content_size,
    fit_content_inline, is_subgrid_in, logical, logical_margins, map_axis, resolve_non_pct,
    rowless_inline_size, rows_are_fixed, slice_line_names, span_size, stretches_explicitly,
    subgrid_slice, track_pct, AutoRowCols, Axis, Item, RowlessInline, Track, EPSILON,
};

const MAX_PROBE_DEPTH: u8 = 64;

thread_local! {
    static PROBE_DEPTH: Cell<u8> = const { Cell::new(0) };
}

struct ProbeGuard;

impl ProbeGuard {
    fn enter() -> Option<Self> {
        PROBE_DEPTH.with(|depth| {
            let value = depth.get();
            if value >= MAX_PROBE_DEPTH {
                return None;
            }
            depth.set(value + 1);
            Some(Self)
        })
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        PROBE_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// The layout of an item at the height of its content, which is there to size its rows. The trial
/// is only here if it can become the layout of the item.
#[derive(Clone, Copy)]
pub(crate) struct Tried {
    pub(super) area_inline: f32,
    pub(super) inline: f32,
    pub(super) outer: f32, // The height with the margins.
    pub(super) abs_block_y: f32,
    pub(super) trial: Option<Trial>,
}

fn trial_space(
    ctx: &LayoutCtx<'_>,
    item: &Item,
    style: &BoxStyle,
    space: &ConstraintSpace,
    container: &BoxStyle,
    ai: f32,
    sub_c: Option<SubgridTracks>,
) -> ConstraintSpace {
    let (mode, dir) = (container.writing_mode, container.direction);
    let justify_items = container.justify_items();
    let basis = Some(ai);
    let p = style.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = style.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(style.margin, basis, mode, dir);
    let ii = pb.inline_start + pb.inline_end;
    let im = [m.inline_start.unwrap_or(0.0), m.inline_end.unwrap_or(0.0)];
    let ic = auto_count(m.inline_start, m.inline_end);
    let ja = effective(
        style.justify_self(),
        justify_items,
        alignment_replaced(ctx, item.id),
    );
    let inline_value = axis_value(style, mode, Axis::Columns);
    let auto_i = inline_value.is_auto_sizing();
    let avail = (ai - ii - im[0] - im[1]).max(0.0);
    let iw = inline_value
        .resolve(basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(style, v.max(0.0), ii))
        .or_else(|| inline_value.stretch_size(avail, basis));
    let wi = iw.unwrap_or_else(|| {
        if ja == AlignValue::Stretch && ic == 0 && auto_i {
            inline_value.calc_size_auto(avail, ii, style.box_sizing, basis)
        } else {
            fit_content_inline(item, ii, im, avail)
        }
    });
    let wi = if style.aspect_ratio().is_some() && !alignment_replaced(ctx, item.id) {
        let stretches = ja == AlignValue::Stretch && ic == 0 && auto_i;
        let axis = RowlessInline {
            area: ai,
            available: avail,
            margins: im,
            size: iw,
            stretch: stretches.then(|| stretches_explicitly(style.justify_self(), justify_items)),
        };
        rowless_inline_size(item, style, mode, pb, axis)
    } else {
        let limit = |value: LengthPctAuto, auto_content: f32| {
            value
                .resolve(basis)
                .filter(|v| v.is_finite())
                .map(|v| content_size(style, v.max(0.0), ii))
                .or_else(|| {
                    value
                        .is_auto_basis_calc()
                        .then(|| value.calc_size_auto(auto_content, ii, style.box_sizing, basis))
                })
        };
        let most =
            limit(axis_max(style, mode, Axis::Columns), f32::INFINITY).unwrap_or(f32::INFINITY);
        wi.min(most)
            .max(limit(axis_min(style, mode, Axis::Columns), 0.0).unwrap_or(0.0))
    };
    let mut cs = space.clone();
    cs.writing_mode = style.writing_mode;
    cs.direction = style.direction;
    cs.set_annotation_space(0.0);
    cs.set_trim_start(false);
    cs.set_trim_end(false);
    cs.available = LogicalSize {
        inline: wi,
        block: 0.0,
    };
    cs.pct_inline = Some(ai);
    cs.fixed_inline = Some(wi);
    cs.used_inline = Some(wi);
    leave_height_open(&mut cs);
    cs.is_new_bfc = true;
    cs.set_fragmentainer_offset(0.0);
    cs.bfc_inline_offset = 0.0;
    cs.orthogonal = false;
    cs.set_subgrid_cols(sub_c);
    cs.ignore_preferred_inline = false;
    cs.set_subgrid_rows(None);
    cs.set_subgrid_gaps(None);
    cs
}

pub(super) fn leave_height_open(space: &mut ConstraintSpace) {
    space.available.block = 0.0;
    space.pct_block = None;
    space.fixed_block = None;
    space.used_block = None;
    space.definite_block = false;
}

fn has_percentage_edges(s: &BoxStyle) -> bool {
    s.margin.iter().any(|v| v.has_percentage())
        || s.padding().iter().any(|v| match v {
            LengthPct::Percent(_)
            | LengthPct::Calc { .. }
            | LengthPct::MinConstPct { .. }
            | LengthPct::MaxConstPct { .. }
            | LengthPct::CalcExpr(_) => true,
            LengthPct::Px(_) => false,
        })
}

fn has_sticky_box(boxes: &crate::box_tree::BoxTree, id: BoxId, stack: &mut Vec<BoxId>) -> bool {
    stack.clear();
    stack.push(id);
    while let Some(current) = stack.pop() {
        let Some(node) = boxes.get(current) else {
            continue;
        };
        if boxes.style_by_id(node.style_id).position == PositionKind::Sticky {
            return true;
        }
        stack.extend(boxes.children(current));
    }
    false
}

fn has_pct_rows(style: &BoxStyle) -> bool {
    match style.grid_template_rows() {
        GridTrackList::Tracks(v) => v.iter().any(track_pct),
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } => before.iter().chain(repeated).chain(after).any(track_pct),
        GridTrackList::Subgrid => false,
    }
}

/// Row heights measured so far, and a prefix sum for where a row starts. Unknown rows above use
/// the average of the known ones, or the track base when nothing is known. The prefix grows as
/// rows are asked in order and is cut back when a height changes or the order jumps back.
struct RowGuess {
    heights: Vec<f32>,
    known: Vec<bool>,
    known_sum: f32,
    known_count: usize,
    prefix: Vec<f32>,
}

impl RowGuess {
    fn new(rows: &[Track]) -> Self {
        Self {
            heights: rows.iter().map(|track| track.base).collect(),
            known: vec![false; rows.len()],
            known_sum: 0.0,
            known_count: 0,
            prefix: vec![0.0],
        }
    }

    fn note(&mut self, row: usize, span: usize, max_b: f32) {
        if span != 1 || row >= self.heights.len() {
            return;
        }
        let new = self.heights[row].max(max_b);
        if !self.known[row] {
            self.known[row] = true;
            self.known_count += 1;
            self.known_sum += new;
        } else if new != self.heights[row] {
            self.known_sum += new - self.heights[row];
        }
        self.heights[row] = new;
        if self.prefix.len() > row + 1 {
            self.prefix.truncate(row + 1);
        }
    }

    fn above(&mut self, row: usize, rows: &[Track], gap: f32) -> f32 {
        let average = if self.known_count > 0 {
            self.known_sum / self.known_count as f32
        } else {
            0.0
        };
        while self.prefix.len() <= row {
            let i = self.prefix.len() - 1;
            let height = if self.known.get(i).copied().unwrap_or(false) {
                self.heights.get(i).copied().unwrap_or(0.0)
            } else if self.known_count > 0 {
                average
            } else {
                rows.get(i).map_or(0.0, |track| track.base)
            };
            let next = self.prefix[i] + height + gap;
            self.prefix.push(next);
        }
        self.prefix[row]
    }
}

pub(super) fn measure_auto_row_heights(
    ctx: &mut LayoutCtx<'_>,
    items: &mut [Item],
    style: &BoxStyle,
    space: &ConstraintSpace,
    columns: AutoRowCols<'_>,
    rows: &[Track],
    keep_trials: bool,
) {
    let AutoRowCols {
        cols,
        gap_c,
        col_names,
        gap_r,
        origin_b,
    } = columns;
    let boxes = ctx.boxes;
    let (mode, dir) = (style.writing_mode, style.direction);
    // The explicit height of the tallest item in each row, for stretched items that cannot stay.
    let mut row_explicit: Vec<f32> = vec![0.0; rows.len()];
    for item in items.iter() {
        if item.row.span != 1 || item.skip_rows {
            continue;
        }
        let Some(node) = boxes.get(item.id) else {
            continue;
        };
        let s = boxes.style_by_id(node.style_id);
        if s.writing_mode.is_vertical() != mode.is_vertical() {
            continue;
        }
        let Some(value) =
            resolve_non_pct(axis_value(s, mode, Axis::Rows)).filter(|v| v.is_finite())
        else {
            continue;
        };
        let ai = (span_size(cols, item.x, item.col.span, gap_c) - item.inset_i).max(0.0);
        let p = s.padding().map(|v| v.resolve_or_zero(Some(ai)).max(0.0));
        let b = s.border.map(|v| v.max(0.0));
        let pb = logical(add(p, b), mode, dir);
        let inset_b = pb.block_start + pb.block_end;
        let m = logical_margins(s.margin, Some(ai), mode, dir);
        let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
        let outer = content_size(s, value.max(0.0), inset_b) + inset_b + mb + item.extra_b;
        if let Some(height) = row_explicit.get_mut(item.y) {
            *height = height.max(outer);
        }
    }
    let mut baseline_entries: Vec<(usize, WritingMode, bool, f32, f32, usize)> = Vec::new();
    // Only fragmentation and print pin text lines by place. Everywhere else the trial order is
    // free, so the largest item is tried first and sits at the bottom of the stack.
    let placed = space.fragmentainer_block_size.is_some() || space.keep_inline_extent.is_some();
    let mut order: Vec<usize> = (0..items.len()).collect();
    if placed {
        sort_keyed(&mut order, &mut |&idx| (items[idx].y, idx));
    } else {
        stable_by(&mut order, &mut |&a, &b| {
            ctx.boxes_inside(items[b].id)
                .cmp(&ctx.boxes_inside(items[a].id))
                .then(items[a].y.cmp(&items[b].y))
                .then(a.cmp(&b))
        });
    }
    let mut guess = RowGuess::new(rows);
    let mut sticky_stack: Vec<BoxId> = Vec::new();
    for idx in order {
        let row = items[idx].y;
        guess.note(row, items[idx].row.span, items[idx].contribution.max_b);
        let above = guess.above(row, rows, gap_r);
        let item = &mut items[idx];
        let Some(node) = boxes.get(item.id) else {
            continue;
        };
        if item.skip_rows {
            continue;
        }
        let replaced = node.kind == BoxKind::Replaced;
        let s = boxes.style_by_id(node.style_id);
        if s.writing_mode.is_vertical() != mode.is_vertical() {
            continue;
        }
        let align_b = effective(s.align_self(), style.align_items(), false);
        // A percentage size in an auto row depends on the row, so it cannot shape its baseline.
        let is_cyclic =
            axis_value(s, mode, Axis::Rows).has_percentage() && !rows_are_fixed(item, rows);
        let aligned =
            !is_cyclic && matches!(align_b, AlignValue::Baseline | AlignValue::LastBaseline);
        let explicit_block = resolve_non_pct(axis_value(s, mode, Axis::Rows))
            .filter(|v| v.is_finite())
            .is_some();
        // A percentage edge resolves against the column width, so the row still needs it.
        let pct_edges = has_percentage_edges(s);
        if explicit_block && !aligned && !pct_edges && !has_block_limits(s) {
            continue;
        }
        let ratio = crate::fc::replaced_oof::effective_ratio(s, boxes.meta_of(item.id, node))
            .filter(|v| v.is_finite() && *v > 0.0);
        let ratio = ratio.filter(|_| !replaced);
        let ai = (span_size(cols, item.x, item.col.span, gap_c) - item.inset_i).max(0.0);
        let ai = item.own_col.as_ref().map_or(ai, |column| column.width(ai));
        let limited = ctx
            .has_keyword_limits(item.id, s)
            .then(|| ctx.with_inline_limits(item.id, s, &area_space(space, mode, dir, (ai, 0.0))));
        let s = limited.as_deref().unwrap_or(s);
        let m = logical_margins(s.margin, Some(ai), mode, dir);
        let auto_inline = axis_value(s, mode, Axis::Columns).is_auto_sizing();
        let stretched_fixed = rows_are_fixed(item, rows)
            && effective(s.align_self(), style.align_items(), false) == AlignValue::Stretch
            && auto_count(m.block_start, m.block_end) == 0
            && auto_inline
            && axis_value(s, mode, Axis::Rows).is_auto_sizing();
        if stretched_fixed && ratio.is_none() {
            continue;
        }
        let sub_col = is_subgrid_in(s, Axis::Columns);
        let auto_block = axis_value(s, mode, Axis::Rows).is_auto_sizing();
        let stretched_not_blank = matches!(align_b, AlignValue::Stretch)
            && auto_block
            && auto_count(m.block_start, m.block_end) == 0
            && row_explicit.get(item.y).copied().unwrap_or(0.0) > 0.0
            && !ctx.stretches_blank(item.id, space);
        // The sticky walk reads a whole subtree, so the cheap tests come before it.
        let known_reject = keep_trials
            && (stretched_not_blank
                || axis_value(s, mode, Axis::Rows).has_percentage()
                || has_pct_rows(style)
                || has_sticky_box(boxes, item.id, &mut sticky_stack));
        let keepable = keep_trials
            && !sub_col
            && ratio.is_none()
            && !aligned
            && space.annotation_space == 0.0
            && !space.trim_start
            && !space.trim_end
            && !replaced
            && !known_reject;
        // The limit leaves items without a height. A trial that may stay has to come out as in
        // any other layout, so only the items that are probed count against the limit.
        let guard = (!keepable).then(ProbeGuard::enter);
        if matches!(guard, Some(None)) {
            continue;
        }
        let sub_c = sub_col.then(|| subgrid_slice(cols, item.x, item.col.span, gap_c));
        let auto_inline_stretches = auto_inline
            && effective(
                s.justify_self(),
                style.justify_items(),
                alignment_replaced(ctx, item.id),
            ) == AlignValue::Stretch;
        let (height, baseline, last_baseline, probed_inline) = if replaced && !auto_inline_stretches
        {
            let area = ConstraintSpace {
                available: crate::geometry::LogicalSize {
                    inline: ai,
                    block: space.available.block,
                },
                pct_inline: Some(ai),
                pct_block: None,
                used_inline: None,
                fixed_inline: None,
                orthogonal: false,
                ignore_preferred_inline: false,
                ..space.clone()
            };
            let meta = crate::fc::replaced_oof::metadata_in(ctx, item.id, &area);
            let size = crate::fc::replaced_oof::resolve_replaced_size(s, &meta, &area);
            (size.to_logical(mode).block, None, None, None)
        } else {
            if sub_col {
                let (axis, reversed) =
                    map_axis(mode, dir, s.writing_mode, s.direction, Axis::Columns);
                let mut names = slice_line_names(col_names, style, axis, item.x, item.col.span);
                if reversed {
                    names.reverse();
                }
                boxes
                    .subgrid_names()
                    .borrow_mut()
                    .insert((item.id, false), names);
            }
            let mut cs = trial_space(ctx, item, s, space, style, ai, sub_c);
            let (probed, trial) = if keepable {
                cs.abs_block_y += origin_b + above + m.block_start.unwrap_or(0.0);
                ctx.try_out(item.id, &cs)
            } else {
                (ctx.probe(item.id, &cs), None)
            };
            item.tried = Some(Tried {
                area_inline: ai,
                inline: cs.available.inline,
                outer: 0.0,
                abs_block_y: cs.abs_block_y,
                trial,
            });
            if sub_col {
                boxes.subgrid_names().borrow_mut().remove(&(item.id, false));
            }
            (
                probed.block_size(mode),
                probed.block_baseline(mode, false),
                probed.block_baseline(mode, true),
                Some(probed.inline_size(mode)),
            )
        };
        let p = s.padding().map(|v| v.resolve_or_zero(Some(ai)).max(0.0));
        let b = s.border.map(|v| v.max(0.0));
        let pb = logical(add(p, b), mode, dir);
        let inset_b = pb.block_start + pb.block_end;
        let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
        let content_h = (height - inset_b).max(0.0);
        let min_b = resolve_non_pct(axis_min(s, mode, Axis::Rows))
            .map(|v| content_size(s, v.max(0.0), inset_b))
            .unwrap_or(0.0)
            .max(0.0);
        let max_b = resolve_non_pct(axis_max(s, mode, Axis::Rows))
            .map(|v| content_size(s, v.max(0.0), inset_b))
            .unwrap_or(f32::INFINITY)
            .max(min_b);
        let outer = content_h.max(min_b).min(max_b) + inset_b + mb + item.extra_b;
        if let Some(tried) = &mut item.tried {
            tried.outer = outer;
        }
        let from_ratio = ratio.zip(probed_inline).map(|(ratio, inline)| {
            let inset_i = pb.inline_start + pb.inline_end;
            let inline = (inline - inset_i).max(0.0);
            let border_box = ratio_border_box(s);
            ratio_block_from_inline(
                ratio,
                inline,
                inset_i,
                inset_b,
                mode.is_vertical(),
                border_box,
            )
        });
        // A table or flex container does not apply its ratio when its height is a percentage.
        let content_h = match from_ratio {
            Some(block)
                if !explicit_block
                    && matches!(
                        node.kind,
                        BoxKind::Table | BoxKind::AnonymousTableWrapper | BoxKind::Flex
                    ) =>
            {
                content_h.max(block)
            }
            _ => content_h,
        };
        let outer = content_h.max(min_b).min(max_b) + inset_b + mb + item.extra_b;
        // Only content that is taller than the ratio makes the box taller.
        let follows_ratio = from_ratio.is_some_and(|block| content_h <= block + EPSILON);
        item.contribution.natural_b = Some(if follows_ratio {
            outer - content_h
        } else {
            outer
        });
        if replaced {
            item.contribution.min_b = outer;
            item.contribution.max_b = outer;
        } else {
            item.contribution.min_b = item.contribution.min_b.max(outer);
            item.contribution.max_b = item.contribution.max_b.max(outer);
        }
        if aligned {
            let last = align_b == AlignValue::LastBaseline;
            let fallback = if style.uses_central_baseline() {
                height * 0.5
            } else {
                height
            };
            let base = if last { last_baseline } else { baseline }.unwrap_or(fallback);
            // The baseline sits inside the frames whose insets this row holds.
            let from_margin = item.frame_b + m.block_start.unwrap_or(0.0) + base;
            let descent = (outer - from_margin).max(0.0);
            // A spanning item shares the first baseline of its first row or the last of its last.
            let row = if last {
                item.y + item.row.span.max(1) - 1
            } else {
                item.y
            };
            baseline_entries.push((row, s.writing_mode, last, from_margin, descent, idx));
        }
        guess.note(item.y, item.row.span, item.contribution.max_b);
    }
    let mut groups: Vec<(usize, WritingMode, bool, f32, f32)> = Vec::new();
    for &(row, item_mode, last, base, descent, _) in &baseline_entries {
        if let Some(group) = groups
            .iter_mut()
            .find(|(r, m, l, _, _)| *r == row && *m == item_mode && *l == last)
        {
            group.3 = group.3.max(base);
            group.4 = group.4.max(descent);
        } else {
            groups.push((row, item_mode, last, base, descent));
        }
    }
    for &(row, item_mode, last, base, descent, idx) in &baseline_entries {
        let required = groups
            .iter()
            .find(|(r, m, l, _, _)| *r == row && *m == item_mode && *l == last)
            .map_or(base + descent, |(_, _, _, b, d)| *b + *d);
        if let Some(item) = items.get_mut(idx) {
            item.contribution.min_b = item.contribution.min_b.max(required);
            item.contribution.max_b = item.contribution.max_b.max(required);
        }
    }
}

/// Constraints that measure an item in its grid area, for limits that name the size of its content.
pub(super) fn area_space(
    space: &ConstraintSpace,
    mode: WritingMode,
    dir: Direction,
    (inline, block): (f32, f32),
) -> ConstraintSpace {
    let size = LogicalSize { inline, block }.to_physical(mode);
    ConstraintSpace::for_viewport(size.width, size.height, mode, dir, space.quirks_mode)
}
