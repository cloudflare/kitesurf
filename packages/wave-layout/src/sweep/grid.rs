// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::fc::grid::{
    add, apply_auto_fit_collapse, area_extent, auto_repeat_iterations, auto_tracks,
    axis_line_names, axis_max, axis_min, axis_value, clamp, collapsed_auto_fit, content_size,
    expanded_tracks, item_row_tracks, logical, logical_margins, offsets, place, positions_aligned,
    resolve_axis, resolve_non_pct, row_span_basis, rows_are_fixed, size_tracks, span_size,
    track_count, track_pct, tracks_from_defs, Axis, Contribution, Item, ItemSet, MAX_TRACKS,
};
use crate::geometry::{Direction, PhysicalRect, WritingMode};
use crate::style_extract::{
    AlignValue, BoxStyle, GridTrackList, LengthPct, LengthPctAuto, OverflowMode, PositionKind,
};
use crate::BoxId;

#[derive(Debug)]
pub(super) enum Refusal {
    Direction,
    Position,
    Multicol,
    Subgrid,
    ContainerRatio,
    ContainerHeight,
    ContainerLimits,
    ItemPosition,
    ItemSize,
    ItemAlign,
    AutoMargin,
    AspectRatio,
    Replaced,
    TableItem,
    Missing,
    Overflow,
}

pub(super) struct ItemSize {
    pub block: f32,
    pub first: f32,
    pub last: f32,
}
pub(super) trait ItemSizes {
    fn style(&self, item: usize) -> &BoxStyle;
    fn is_replaced(&self, item: usize) -> bool;
    fn is_table(&self, item: usize) -> bool;
    /// Intrinsic content sizes with the percentage block basis the old contribution uses.
    fn intrinsic(&mut self, item: usize, block: Option<f32>) -> (f32, f32);
    /// Layout at a used content inline size, the area inline basis and a content block size.
    fn at(
        &mut self,
        item: usize,
        inline: f32,
        area_inline: f32,
        block: Option<f32>,
    ) -> Option<ItemSize>;
}

#[derive(Default)]
pub(super) struct Grid {
    items: Vec<Item>,
    pub rects: Vec<PhysicalRect>,
    pub first: Option<f32>,
    pub last: Option<f32>,
}

fn stretches(a: AlignValue, b: AlignValue) -> bool {
    let value = match a {
        AlignValue::Auto => match b {
            AlignValue::Auto | AlignValue::Normal => AlignValue::Stretch,
            value => value,
        },
        AlignValue::Normal => AlignValue::Stretch,
        value => value,
    };
    value == AlignValue::Stretch
}

fn check(s: &BoxStyle) -> Result<(), Refusal> {
    if s.direction == Direction::Rtl || s.writing_mode.is_vertical() {
        return Err(Refusal::Direction);
    }
    if matches!(s.position, PositionKind::Absolute | PositionKind::Fixed) {
        return Err(Refusal::Position);
    }
    if s.is_multicol() {
        return Err(Refusal::Multicol);
    }
    if matches!(s.grid_template_columns, GridTrackList::Subgrid)
        || matches!(s.grid_template_rows, GridTrackList::Subgrid)
    {
        return Err(Refusal::Subgrid);
    }
    if s.aspect_ratio.is_some() {
        return Err(Refusal::ContainerRatio);
    }
    if !s.height.is_auto() && resolve_non_pct(s.height).is_none() {
        return Err(Refusal::ContainerHeight);
    }
    if !s.min_height.is_auto() || !s.max_height.is_auto() {
        return Err(Refusal::ContainerLimits);
    }
    Ok(())
}

fn keyword(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
            | LengthPctAuto::Stretch
            | LengthPctAuto::CalcSize { .. }
    )
}

fn check_item(
    s: &BoxStyle,
    justify_items: AlignValue,
    align_items: AlignValue,
    replaced: bool,
    table: bool,
) -> Result<(), Refusal> {
    if replaced {
        return Err(Refusal::Replaced);
    }
    if table {
        return Err(Refusal::TableItem);
    }
    if s.position != PositionKind::Static {
        return Err(Refusal::ItemPosition);
    }
    if s.aspect_ratio.is_some() {
        return Err(Refusal::AspectRatio);
    }
    if keyword(s.width)
        || keyword(s.height)
        || keyword(s.min_width)
        || keyword(s.max_width)
        || keyword(s.min_height)
        || keyword(s.max_height)
    {
        return Err(Refusal::ItemSize);
    }
    if !stretches(s.justify_self, justify_items) || !stretches(s.align_self, align_items) {
        return Err(Refusal::ItemAlign);
    }
    if s.margin.iter().any(|m| m.is_auto()) {
        return Err(Refusal::AutoMargin);
    }
    Ok(())
}

fn contribution(
    s: &BoxStyle,
    min_content: f32,
    max_content: f32,
    block_basis: Option<f32>,
    mode: WritingMode,
    dir: Direction,
) -> Contribution {
    let p = s.padding.map(|v| v.resolve_or_zero(None).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(s.margin, None, mode, dir);
    let mi = m.inline_start.unwrap_or(0.0) + m.inline_end.unwrap_or(0.0);
    let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
    let inset_i = pb.inline_start + pb.inline_end;
    let inset_b = pb.block_start + pb.block_end;
    let inline_value = axis_value(s, mode, Axis::Columns);
    let width_auto = inline_value.is_auto() || inline_value.has_percentage();
    let height_auto = axis_value(s, mode, Axis::Rows).is_auto()
        || axis_value(s, mode, Axis::Rows).has_percentage();
    let preferred_raw = inline_value.resolve(None).filter(|v| v.is_finite());
    let preferred_i = preferred_raw
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(0.0);
    let min_i_limit = axis_min(s, mode, Axis::Columns)
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(0.0);
    let max_i_limit = axis_max(s, mode, Axis::Columns)
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(f32::INFINITY)
        .max(min_i_limit);
    let (minc, maxc) = match inline_value {
        LengthPctAuto::MinContent => {
            let v = clamp(min_content, min_i_limit, max_i_limit);
            (v, v)
        }
        LengthPctAuto::MaxContent => {
            let v = clamp(max_content.max(min_content), min_i_limit, max_i_limit);
            (v, v)
        }
        _ if preferred_raw.is_some() => {
            let v = clamp(preferred_i, min_i_limit, max_i_limit);
            (v, v)
        }
        _ => {
            let minc = clamp(min_content.max(preferred_i), min_i_limit, max_i_limit);
            let maxc = clamp(
                max_content.max(preferred_i).max(minc),
                min_i_limit,
                max_i_limit,
            );
            (minc, maxc)
        }
    };
    let preferred_b = axis_value(s, mode, Axis::Rows)
        .resolve(block_basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), inset_b));
    let (mut minb, mut maxb) = match preferred_b {
        Some(v) => (v, v),
        None => (0.0, 0.0),
    };
    let min_b_limit = resolve_non_pct(axis_min(s, mode, Axis::Rows))
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .unwrap_or(0.0);
    let max_b_limit = resolve_non_pct(axis_max(s, mode, Axis::Rows))
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .unwrap_or(f32::INFINITY)
        .max(min_b_limit);
    minb = clamp(minb, min_b_limit, max_b_limit);
    maxb = clamp(maxb.max(minb), min_b_limit, max_b_limit);
    let edges_i = inset_i + mi;
    let edges_b = inset_b + mb;
    let scrolls = matches!(
        s.overflow_x,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    );
    let has_floor = |axis: Axis| scrolls || !axis_min(s, mode, axis).is_auto();
    Contribution {
        floor_i: (width_auto && has_floor(Axis::Columns)).then_some(min_i_limit + edges_i),
        floor_b: (height_auto && has_floor(Axis::Rows)).then_some(min_b_limit + edges_b),
        min_i: minc + edges_i,
        max_i: maxc + edges_i,
        min_b: minb + edges_b,
        max_b: maxb + edges_b,
        natural_b: None,
        inline_auto: width_auto,
        block_auto: height_auto,
        zero_min_i: (width_auto && axis_min(s, mode, Axis::Columns).is_auto()).then_some(edges_i),
        zero_min_b: (height_auto && axis_min(s, mode, Axis::Rows).is_auto()).then_some(edges_b),
        baseline_i: 0.0,
    }
}

fn has_percentage_edges(s: &BoxStyle) -> bool {
    s.margin.iter().any(|v| v.has_percentage())
        || s.padding.iter().any(|p| !matches!(p, LengthPct::Px(_)))
}

fn item_inline_width(s: &BoxStyle, aw: f32, ii: f32, ml: f32, mr: f32, mode: WritingMode) -> f32 {
    let ia = (aw - ii - ml - mr).max(0.0);
    let inline_min = axis_min(s, mode, Axis::Columns)
        .resolve(Some(aw))
        .map(|v| content_size(s, v.max(0.0), ii))
        .unwrap_or(0.0);
    let inline_max = axis_max(s, mode, Axis::Columns)
        .resolve(Some(aw))
        .map(|v| content_size(s, v.max(0.0), ii))
        .unwrap_or(f32::INFINITY);
    let iw = axis_value(s, mode, Axis::Columns)
        .resolve(Some(aw))
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), ii))
        .map(|v| clamp(v, inline_min, inline_max));
    let wi = iw.unwrap_or(ia);
    clamp(wi, inline_min, inline_max)
}

fn item_block_height(s: &BoxStyle, ah: f32, ib: f32, mt: f32, mb: f32, mode: WritingMode) -> f32 {
    let ba = (ah - ib - mt - mb).max(0.0);
    let bh = axis_value(s, mode, Axis::Rows)
        .resolve(Some(ah))
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), ib));
    let min_b = axis_min(s, mode, Axis::Rows)
        .resolve(Some(ah))
        .map(|v| content_size(s, v.max(0.0), ib))
        .unwrap_or(0.0);
    let max_b = axis_max(s, mode, Axis::Rows)
        .resolve(Some(ah))
        .map(|v| content_size(s, v.max(0.0), ib))
        .unwrap_or(f32::INFINITY);
    clamp(bh.unwrap_or(ba), min_b, max_b)
}

/// Content-box insets and margins of an item, resolved at an area inline size.
fn item_edges(
    s: &BoxStyle,
    basis: Option<f32>,
    mode: WritingMode,
    dir: Direction,
) -> (f32, f32, f32, f32, f32, f32) {
    let p = s.padding.map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(s.margin, basis, mode, dir);
    let ii = pb.inline_start + pb.inline_end;
    let ib = pb.block_start + pb.block_end;
    let ml = m.inline_start.unwrap_or(0.0);
    let mr = m.inline_end.unwrap_or(0.0);
    let mt = m.block_start.unwrap_or(0.0);
    let mb = m.block_end.unwrap_or(0.0);
    (ii, ib, ml, mr, mt, mb)
}

fn area_span(sizes: &[f32], positions: &[f32], start: usize, span: usize, gap: f32) -> (f32, f32) {
    let origin = positions.get(start).copied().unwrap_or(0.0);
    let end = start.saturating_add(span).min(sizes.len());
    if start >= end {
        return (origin, 0.0);
    }
    let mut size = 0.0;
    for i in start..end {
        size += sizes[i];
        if i + 1 < end {
            let step = positions
                .get(i + 1)
                .map_or(sizes[i] + gap, |&next| next - positions[i]);
            size += (step - sizes[i]).max(0.0);
        }
    }
    (origin, size.max(0.0))
}

impl Grid {
    pub(super) fn run(
        &mut self,
        s: &BoxStyle,
        width: f32,
        height: Option<f32>,
        count: usize,
        q: &mut impl ItemSizes,
    ) -> Result<f32, Refusal> {
        check(s)?;
        self.items.clear();
        self.rects.clear();
        self.first = None;
        self.last = None;
        let (mode, dir) = (s.writing_mode, s.direction);
        let cg = s.column_gap.resolve(width).max(0.0);
        let rg = s.row_gap.resolve(height.unwrap_or_default()).max(0.0);
        let mut col_defs =
            expanded_tracks(&s.grid_template_columns, Some(width), Some(width), None, cg);
        let nc = track_count(
            &s.grid_template_columns,
            None,
            Some(width),
            Some(width),
            None,
            cg,
        )
        .max(area_extent(s, Axis::Columns));
        let mut row_defs = expanded_tracks(&s.grid_template_rows, height, height, None, rg);
        let nr = track_count(&s.grid_template_rows, None, height, height, None, rg)
            .max(area_extent(s, Axis::Rows));
        let col_auto = auto_repeat_iterations(s, Axis::Columns, col_defs.len());
        let row_auto = auto_repeat_iterations(s, Axis::Rows, row_defs.len());
        let col_names = axis_line_names(s, Axis::Columns, col_defs.len(), col_auto);
        let row_names = axis_line_names(s, Axis::Rows, row_defs.len(), row_auto);
        let fixed_rows = item_row_tracks(&row_defs, nr, rg, height);
        for n in 0..count {
            let (col, row, block_basis) = {
                let c = q.style(n);
                check_item(
                    c,
                    s.justify_items,
                    s.align_items,
                    q.is_replaced(n),
                    q.is_table(n),
                )?;
                let col = resolve_axis(c.grid_column, c.grid_rare(), Axis::Columns, &col_names, nc);
                let row = resolve_axis(c.grid_row, c.grid_rare(), Axis::Rows, &row_names, nr);
                let row_start = row.start.map_or(0, |v| v.max(0) as usize);
                let block_basis = row_span_basis(&fixed_rows, row_start, row.span, rg);
                (col, row, block_basis)
            };
            let (min_content, max_content) = q.intrinsic(n, block_basis);
            let c = q.style(n);
            self.items.push(Item {
                id: BoxId::from_index(n as u32).ok_or(Refusal::Overflow)?,
                col,
                row,
                x: 0,
                y: 0,
                contribution: contribution(c, min_content, max_content, block_basis, mode, dir),
                skip_cols: false,
                skip_rows: false,
                overflow_line: None,
                inset_i: 0.0,
                extra_b: 0.0,
                frame_b: 0.0,
                frame_i: 0.0,
                inherited_rows: false,
                own_col: None,
                tried: None,
            });
        }
        let (ro, co) = offsets(&self.items);
        let mut size = place(&mut self.items, s, nr, nc, ro, co);
        if let Some(keep) = collapsed_auto_fit(
            &s.grid_template_columns,
            co,
            &self.items,
            Axis::Columns,
            col_defs.len(),
        ) {
            let max_end = apply_auto_fit_collapse(&keep, co, &mut self.items, Axis::Columns);
            let mut index = 0;
            col_defs.retain(|_| {
                let kept = keep.get(index).copied().unwrap_or(true);
                index += 1;
                kept
            });
            size.cols = max_end.max(co + col_defs.len()).clamp(1, MAX_TRACKS);
        }
        if let Some(keep) = collapsed_auto_fit(
            &s.grid_template_rows,
            ro,
            &self.items,
            Axis::Rows,
            row_defs.len(),
        ) {
            let max_end = apply_auto_fit_collapse(&keep, ro, &mut self.items, Axis::Rows);
            let mut index = 0;
            row_defs.retain(|_| {
                let kept = keep.get(index).copied().unwrap_or(true);
                index += 1;
                kept
            });
            size.rows = max_end.max(ro + row_defs.len()).clamp(1, MAX_TRACKS);
        }
        let ctracks = tracks_from_defs(
            &col_defs,
            auto_tracks(s, Axis::Columns),
            size.cols,
            co,
            Some(width),
        );
        let rtracks =
            tracks_from_defs(&row_defs, auto_tracks(s, Axis::Rows), size.rows, ro, height);
        let cols = size_tracks(
            ctracks,
            ItemSet {
                items: &self.items,
                extra: &[],
            },
            Axis::Columns,
            cg,
            Some(width),
            false,
            s.justify_content,
        );
        for n in 0..self.items.len() {
            let aw = span_size(&cols, self.items[n].x, self.items[n].col.span, cg);
            let prepared = {
                let c = q.style(n);
                if rows_are_fixed(&self.items[n], &rtracks)
                    && c.width.is_auto()
                    && c.height.is_auto()
                {
                    None
                } else if resolve_non_pct(c.height).is_some() && !has_percentage_edges(c) {
                    None
                } else {
                    let (ii, ib, ml, mr, mt, mb) = item_edges(c, Some(aw), mode, dir);
                    let content_inline = item_inline_width(c, aw, ii, ml, mr, mode);
                    let min_b = resolve_non_pct(axis_min(c, mode, Axis::Rows))
                        .map(|v| content_size(c, v.max(0.0), ib))
                        .unwrap_or(0.0)
                        .max(0.0);
                    let max_b = resolve_non_pct(axis_max(c, mode, Axis::Rows))
                        .map(|v| content_size(c, v.max(0.0), ib))
                        .unwrap_or(f32::INFINITY)
                        .max(min_b);
                    Some((content_inline, ib, mt, mb, min_b, max_b))
                }
            };
            let Some((content_inline, ib, mt, mb, min_b, max_b)) = prepared else {
                continue;
            };
            let size = q.at(n, content_inline, aw, None).ok_or(Refusal::Missing)?;
            let content_h = (size.block - ib).max(0.0);
            let outer = content_h.max(min_b).min(max_b) + ib + mt + mb;
            let contrib = &mut self.items[n].contribution;
            contrib.min_b = contrib.min_b.max(outer);
            contrib.max_b = contrib.max_b.max(outer);
            contrib.natural_b = Some(outer);
        }
        let mut rows = size_tracks(
            rtracks,
            ItemSet {
                items: &self.items,
                extra: &[],
            },
            Axis::Rows,
            rg,
            height,
            height.is_none(),
            s.align_content,
        );
        let auto_b = rows.iter().sum::<f32>() + rg * rows.len().saturating_sub(1) as f32;
        let content_b = height.unwrap_or(auto_b);
        let final_gap_r = if height.is_none() {
            s.row_gap.resolve(content_b).max(0.0)
        } else {
            rg
        };
        let rows_have_pct = match &s.grid_template_rows {
            GridTrackList::Tracks(v) => v.iter().any(track_pct),
            GridTrackList::AutoRepeat {
                before,
                repeated,
                after,
                ..
            } => before.iter().chain(repeated).chain(after).any(track_pct),
            GridTrackList::Subgrid => false,
        };
        if height.is_none() && rows_have_pct {
            let basis = Some(content_b);
            let pct_tracks =
                tracks_from_defs(&row_defs, auto_tracks(s, Axis::Rows), size.rows, ro, basis);
            rows = size_tracks(
                pct_tracks,
                ItemSet {
                    items: &self.items,
                    extra: &[],
                },
                Axis::Rows,
                final_gap_r,
                basis,
                false,
                s.align_content,
            );
        }
        let xs = positions_aligned(
            &cols,
            cg,
            0.0,
            width,
            s.justify_content,
            s.justify_content_safe(),
            true,
            mode,
            dir,
        );
        let ys = positions_aligned(
            &rows,
            final_gap_r,
            0.0,
            content_b,
            s.align_content,
            s.align_content_safe(),
            false,
            mode,
            dir,
        );
        let (mut first_row, mut last_row) = (usize::MAX, 0usize);
        for n in 0..self.items.len() {
            let (ix, ispan, iy, rspan) = {
                let i = &self.items[n];
                (i.x, i.col.span, i.y, i.row.span)
            };
            let (ax, aw) = area_span(&cols, &xs, ix, ispan, cg);
            let (ay, ah) = area_span(&rows, &ys, iy, rspan, final_gap_r);
            let c = q.style(n);
            let (ii, ib, ml, mr, mt, mb) = item_edges(c, Some(aw), mode, dir);
            let content_inline = item_inline_width(c, aw, ii, ml, mr, mode);
            let content_block = item_block_height(c, ah, ib, mt, mb, mode);
            let laid = q
                .at(n, content_inline, aw, Some(content_block))
                .ok_or(Refusal::Missing)?;
            let rect = PhysicalRect {
                x: ax + ml,
                y: ay + mt,
                width: content_inline + ii,
                height: laid.block,
            };
            if iy < first_row {
                first_row = iy;
                self.first = Some(rect.y + laid.first);
            }
            if iy >= last_row {
                last_row = iy;
                self.last = Some(rect.y + laid.last);
            }
            self.rects.push(rect);
        }
        Ok(content_b)
    }
}
