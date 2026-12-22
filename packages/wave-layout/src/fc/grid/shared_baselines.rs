// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Baseline groups shared across subgrids and inline-axis track growth.

use super::*;

/// A baseline-aligned item of a subgrid, in the coordinates of the grid that holds the record.
#[derive(Clone, Debug)]
pub(crate) struct SharedBaseline {
    pub(crate) fragment: FragmentId,
    pub(crate) rows: bool,
    pub(crate) line: usize,
    pub(crate) mode: WritingMode,
    pub(crate) last: bool,
    pub(crate) wanted: f32,
    pub(crate) placed: f32,
    pub(crate) start: f32,
    pub(crate) end: f32,
}

/// Which edge of its columns an item measures its inline baseline from (true for the end), and
/// that baseline's offset from the item's inline start. Items share a baseline when they start
/// from the same side of the column; a last baseline counts from the opposite side.
/// `own` is the baseline of an orthogonal item, measured from its block start.
pub(super) fn inline_baseline_group(
    own: Option<f32>,
    item_mode: WritingMode,
    mode: WritingMode,
    dir: Direction,
    border: f32,
    last: bool,
) -> (bool, f32) {
    let start = inline_start_side(mode, dir);
    let item_start = block_start_side(item_mode);
    let side = if mode.is_vertical() {
        PhysSide::Top
    } else if item_mode.is_vertical() {
        item_start
    } else {
        start
    };
    // From the left or top edge. A box without a baseline uses its left edge, or its middle in
    // a vertical grid.
    let baseline = match own {
        Some(value) if item_start == PhysSide::Right => border - value,
        Some(value) => value,
        None if mode.is_vertical() => border * 0.5,
        None => 0.0,
    };
    let from_start = match start {
        PhysSide::Left | PhysSide::Top => baseline,
        PhysSide::Right | PhysSide::Bottom => border - baseline,
    };
    ((side != start) != last, from_start)
}

/// True when any item aligns on a baseline in the grid's inline axis.
pub(super) fn has_inline_baseline(
    ctx: &LayoutCtx<'_>,
    items: &[Item],
    extra: &[Item],
    style: &BoxStyle,
) -> bool {
    items.iter().chain(extra.iter()).any(|item| {
        let Some(node) = ctx.boxes.get(item.id) else {
            return false;
        };
        if item.skip_cols {
            return false;
        }
        let s = ctx.boxes.style_by_id(node.style_id);
        if s.grid_template_columns == GridTrackList::Subgrid {
            return false;
        }
        matches!(
            effective(
                s.justify_self,
                style.justify_items,
                alignment_replaced(ctx, item.id)
            ),
            AlignValue::Baseline | AlignValue::LastBaseline
        )
    })
}

/// Raise auto and intrinsic columns to hold the baseline groups they contain.
pub(super) fn grow_columns_for_baselines(
    ctx: &mut LayoutCtx<'_>,
    items: &mut [Item],
    extra: &mut [Item],
    style: &BoxStyle,
    space: &ConstraintSpace,
) {
    let boxes = ctx.boxes;
    let (mode, dir) = (style.writing_mode, style.direction);
    let mut entries: Vec<(usize, bool, f32, f32, bool, usize)> = Vec::new();
    for (is_extra, list) in [(false, &*items), (true, &*extra)] {
        for (idx, item) in list.iter().enumerate() {
            let Some(node) = boxes.get(item.id) else {
                continue;
            };
            if item.skip_cols {
                continue;
            }
            let s = boxes.style_by_id(node.style_id);
            if s.grid_template_columns == GridTrackList::Subgrid {
                continue;
            }
            let align = effective(
                s.justify_self,
                style.justify_items,
                alignment_replaced(ctx, item.id),
            );
            if !matches!(align, AlignValue::Baseline | AlignValue::LastBaseline) {
                continue;
            }
            // A percentage size in an auto column depends on the column it sizes.
            if axis_value(s, mode, Axis::Columns).has_percentage() {
                continue;
            }
            let last = align == AlignValue::LastBaseline;
            let ai = (item.contribution.max_i - item.inset_i).max(0.0);
            let m = logical_margins(s.margin, Some(ai), mode, dir);
            let im0 = m.inline_start.unwrap_or(0.0);
            let im1 = m.inline_end.unwrap_or(0.0);
            let orthogonal = s.writing_mode.is_vertical() != mode.is_vertical();
            let (border_i, own) = if orthogonal {
                let probed = probe_item_space(ctx, item, s, space, style, ai, None);
                (
                    probed.block_size(s.writing_mode),
                    probed.block_baseline(s.writing_mode, last),
                )
            } else {
                let outer = item.contribution.max_i.max(item.contribution.min_i);
                (outer - im0 - im1, None)
            };
            let (end, inline_baseline) =
                inline_baseline_group(own, s.writing_mode, mode, dir, border_i, last);
            let outer = border_i + im0 + im1;
            let base = if end {
                im1 + (border_i - inline_baseline)
            } else {
                im0 + inline_baseline
            };
            let rest = (outer - base).max(0.0);
            let col = if end {
                item.x + item.col.span.max(1) - 1
            } else {
                item.x
            };
            entries.push((col, end, base, rest, is_extra, idx));
        }
    }
    if entries.is_empty() {
        return;
    }
    let mut groups: Vec<(usize, bool, f32, f32)> = Vec::new();
    for &(col, end, base, rest, _, _) in &entries {
        if let Some(group) = groups
            .iter_mut()
            .find(|(c, e, _, _)| *c == col && *e == end)
        {
            group.2 = group.2.max(base);
            group.3 = group.3.max(rest);
        } else {
            groups.push((col, end, base, rest));
        }
    }
    for &(col, end, base, rest, is_extra, idx) in &entries {
        let required = groups
            .iter()
            .find(|(c, e, _, _)| *c == col && *e == end)
            .map_or(base + rest, |(_, _, b, d)| *b + *d);
        let list = if is_extra { &mut *extra } else { &mut *items };
        if let Some(item) = list.get_mut(idx) {
            item.contribution.min_i = item.contribution.min_i.max(required);
            item.contribution.max_i = item.contribution.max_i.max(required);
        }
    }
}

/// The value of a table at `line` for `mode`; column groups share across writing modes.
pub(super) fn table_base(
    table: &[Vec<(WritingMode, f32)>],
    line: usize,
    mode: WritingMode,
    rows: bool,
) -> f32 {
    let Some(groups) = table.get(line) else {
        return 0.0;
    };
    if rows {
        groups
            .iter()
            .find(|(m, _)| *m == mode)
            .map_or(0.0, |(_, value)| *value)
    } else {
        groups
            .iter()
            .map(|(_, value)| *value)
            .fold(0.0_f32, f32::max)
    }
}

/// Convert the subgrid records of the laid children to this grid's coordinates.
pub(super) fn collect_shared(
    ctx: &mut LayoutCtx<'_>,
    laid: &[Laid],
    cols: &[f32],
    cpos: &[f32],
    gap_c: f32,
    ox: f32,
    rows: &[f32],
    rpos: &[f32],
    gap_r: f32,
    oy: f32,
    mode: WritingMode,
    dir: Direction,
) -> Vec<SharedBaseline> {
    let mut out = Vec::new();
    for child in laid {
        let records = ctx.fragments.take_subgrid_baselines(child.id);
        if records.is_empty() {
            continue;
        }
        for mut record in records {
            let child_axis = if record.rows {
                Axis::Rows
            } else {
                Axis::Columns
            };
            let (axis, reversed) = map_axis(mode, dir, child.mode, child.direction, child_axis);
            let (start, span) = if axis == Axis::Rows {
                (child.row, child.last_row - child.row + 1)
            } else {
                (child.col, child.last_col - child.col + 1)
            };
            let mut local = record.line;
            if local >= span {
                continue;
            }
            if reversed {
                local = span - 1 - local;
            }
            record.line = start + local;
            record.rows = axis == Axis::Rows;
            if reversed {
                let size = if record.rows {
                    child.block
                } else {
                    child.inline
                };
                let old_start = record.start;
                let old_end = record.end;
                record.start = size - old_end;
                record.end = size - old_start;
                // The same physical edge is the other end of the track in this grid.
                record.last = !record.last;
            }
            let (sizes, positions, gap, fallback) = if record.rows {
                (rows, rpos, gap_r, oy)
            } else {
                (cols, cpos, gap_c, ox)
            };
            let (track_start, track_size) =
                area_span(sizes, positions, record.line, 1, gap, fallback);
            let track_end = track_start + track_size;
            let pos = if record.rows { child.y } else { child.x };
            let d = if record.last {
                track_end - (pos + record.end)
            } else {
                pos + record.start - track_start
            };
            record.wanted += d;
            record.placed += d;
            record.start = track_start;
            record.end = track_end;
            out.push(record);
        }
    }
    out
}

/// Raise the four group tables with the values the subgrid records bring.
pub(super) fn raise_tables(
    shared: &[SharedBaseline],
    baselines: &mut [Vec<(WritingMode, f32)>],
    last_baselines: &mut [Vec<(WritingMode, f32)>],
    inline_baselines: &mut [Vec<(WritingMode, f32)>],
    last_inline_baselines: &mut [Vec<(WritingMode, f32)>],
) {
    for record in shared {
        let table = match (record.rows, record.last) {
            (true, false) => &mut *baselines,
            (true, true) => &mut *last_baselines,
            (false, false) => &mut *inline_baselines,
            (false, true) => &mut *last_inline_baselines,
        };
        let Some(groups) = table.get_mut(record.line) else {
            continue;
        };
        if let Some((_, existing)) = groups.iter_mut().find(|(mode, _)| *mode == record.mode) {
            *existing = existing.max(record.wanted);
        } else {
            groups.push((record.mode, record.wanted));
        }
    }
}

/// Move the subgrid items whose shared group grew in this grid.
pub(super) fn apply_shared(
    ctx: &mut LayoutCtx<'_>,
    shared: &mut [SharedBaseline],
    baselines: &[Vec<(WritingMode, f32)>],
    last_baselines: &[Vec<(WritingMode, f32)>],
    inline_baselines: &[Vec<(WritingMode, f32)>],
    last_inline_baselines: &[Vec<(WritingMode, f32)>],
    mode: WritingMode,
    reverse_x: bool,
    reverse_y: bool,
) {
    let vertical = mode.is_vertical();
    for record in shared.iter_mut() {
        let table = match (record.rows, record.last) {
            (true, false) => baselines,
            (true, true) => last_baselines,
            (false, false) => inline_baselines,
            (false, true) => last_inline_baselines,
        };
        let base = table_base(table, record.line, record.mode, record.rows);
        let delta = base - record.placed;
        if delta.abs() > 1e-3 {
            let along_x = record.rows == vertical;
            let reverse = if record.rows {
                if vertical {
                    reverse_x
                } else {
                    reverse_y
                }
            } else if vertical {
                reverse_y
            } else {
                reverse_x
            };
            let sign = if reverse { -1.0 } else { 1.0 };
            let shift = delta * sign * if record.last { -1.0 } else { 1.0 };
            if let Some(fragment) = ctx.fragments.get_mut(record.fragment) {
                if along_x {
                    fragment.border_rect.x += shift;
                } else {
                    fragment.border_rect.y += shift;
                }
            }
        }
        record.placed = base;
    }
}

/// The records this grid passes to its parent when it is itself a subgrid in that axis.
pub(super) fn record_shared(
    laid: &[Laid],
    shared: Vec<SharedBaseline>,
    baselines: &[Vec<(WritingMode, f32)>],
    last_baselines: &[Vec<(WritingMode, f32)>],
    inline_baselines: &[Vec<(WritingMode, f32)>],
    last_inline_baselines: &[Vec<(WritingMode, f32)>],
    rows: &[f32],
    rpos: &[f32],
    gap_r: f32,
    oy: f32,
    cols: &[f32],
    cpos: &[f32],
    gap_c: f32,
    ox: f32,
    subgrid_rows: bool,
    subgrid_cols: bool,
) -> Vec<SharedBaseline> {
    let mut out: Vec<SharedBaseline> = shared
        .into_iter()
        .filter(|record| (record.rows && subgrid_rows) || (!record.rows && subgrid_cols))
        .collect();
    for child in laid {
        if subgrid_rows
            && matches!(
                child.align_b,
                AlignValue::Baseline | AlignValue::LastBaseline
            )
        {
            let last = child.align_b == AlignValue::LastBaseline;
            let line = if last { child.last_row } else { child.row };
            let (table, own) = if last {
                (
                    last_baselines,
                    child.block - child.last_baseline + child.bm[1],
                )
            } else {
                (baselines, child.bm[0] + child.baseline)
            };
            let base = table_base(table, line, child.mode, true);
            let (start, size) = area_span(rows, rpos, line, 1, gap_r, oy);
            let end = start + size;
            let placed = if last {
                end - (child.y + child.last_baseline)
            } else {
                child.y + child.baseline - start
            };
            out.push(SharedBaseline {
                fragment: child.id,
                rows: true,
                line,
                mode: child.mode,
                last,
                wanted: placed - base + own,
                placed,
                start,
                end,
            });
        }
        if subgrid_cols && child.inline_baseline_aligned() {
            let last = child.inline_end_group;
            let line = if last { child.last_col } else { child.col };
            let (table, own) = if last {
                (
                    last_inline_baselines,
                    child.inline - child.inline_baseline + child.im[1],
                )
            } else {
                (inline_baselines, child.im[0] + child.inline_baseline)
            };
            let base = table_base(table, line, child.mode, false);
            let (start, size) = area_span(cols, cpos, line, 1, gap_c, ox);
            let end = start + size;
            let placed = if last {
                end - (child.x + child.inline_baseline)
            } else {
                child.x + child.inline_baseline - start
            };
            out.push(SharedBaseline {
                fragment: child.id,
                rows: false,
                line,
                mode: child.mode,
                last,
                wanted: placed - base + own,
                placed,
                start,
                end,
            });
        }
    }
    out
}
