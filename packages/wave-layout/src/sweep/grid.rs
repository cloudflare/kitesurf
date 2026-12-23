// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::fc::grid::{
    auto_tracks, offsets, place, positions_aligned, resolve_axis, size_tracks, span_size,
    track_count, tracks, Axis, Contribution, Item, ItemSet,
};
use crate::geometry::{Direction, PhysicalRect};
use crate::style_extract::{BoxStyle, GridTrackList, LengthPctAuto, PositionKind};
use crate::BoxId;

#[derive(Debug)]
pub(super) enum Refusal {
    Direction,
    Position,
    Multicol,
    Subgrid,
    ItemSize,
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
    fn intrinsic(&mut self, item: usize) -> (f32, f32);
    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> Option<ItemSize>;
}

#[derive(Default)]
pub(super) struct Grid {
    items: Vec<Item>,
    pub rects: Vec<PhysicalRect>,
    pub first: Option<f32>,
    pub last: Option<f32>,
}

fn check(s: &BoxStyle) -> Result<(), Refusal> {
    if s.direction == Direction::Rtl || s.writing_mode.is_vertical() {
        return Err(Refusal::Direction);
    }
    if s.position != PositionKind::Static {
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
    Ok(())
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
        let cg = s.column_gap.resolve(width).max(0.0);
        let rg = s.row_gap.resolve(height.unwrap_or_default()).max(0.0);
        let nc = track_count(&s.grid_template_columns, None, Some(width), None, None, cg);
        let nr = track_count(&s.grid_template_rows, None, height, None, None, rg);
        for n in 0..count {
            let c = q.style(n);
            check(c)?;
            if !matches!(c.width, LengthPctAuto::Auto) || !matches!(c.height, LengthPctAuto::Auto) {
                return Err(Refusal::ItemSize);
            }
            let col = resolve_axis(c.grid_column, c.grid_rare(), Axis::Columns, &[], nc);
            let row = resolve_axis(c.grid_row, c.grid_rare(), Axis::Rows, &[], nr);
            let mut contribution = Contribution::default();
            (contribution.min_i, contribution.max_i) = q.intrinsic(n);
            contribution.inline_auto = true;
            contribution.block_auto = true;
            self.items.push(Item {
                id: BoxId::from_index(n as u32).ok_or(Refusal::Overflow)?,
                col,
                row,
                x: 0,
                y: 0,
                contribution,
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
        let size = place(&mut self.items, s, nr, nc, ro, co);
        let cols = tracks(
            &s.grid_template_columns,
            auto_tracks(s, Axis::Columns),
            size.cols,
            co,
            nc,
            Some(width),
            None,
            None,
            None,
            cg,
        );
        let cols = size_tracks(
            cols,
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
        let xs = positions_aligned(
            &cols,
            cg,
            0.0,
            width,
            s.justify_content,
            s.justify_content_safe(),
            true,
            s.writing_mode,
            s.direction,
        );
        for (n, i) in self.items.iter_mut().enumerate() {
            let w = span_size(&cols, i.x, i.col.span, cg);
            let h = q.at(n, w, None).ok_or(Refusal::Missing)?.block;
            i.contribution.min_b = h;
            i.contribution.max_b = h;
            i.contribution.natural_b = Some(h);
            self.rects.push(PhysicalRect {
                x: *xs.get(i.x).ok_or(Refusal::Overflow)?,
                y: 0.0,
                width: w,
                height: h,
            });
        }
        let rows = tracks(
            &s.grid_template_rows,
            auto_tracks(s, Axis::Rows),
            size.rows,
            ro,
            nr,
            height,
            None,
            None,
            None,
            rg,
        );
        let rows = size_tracks(
            rows,
            ItemSet {
                items: &self.items,
                extra: &[],
            },
            Axis::Rows,
            rg,
            height,
            false,
            s.align_content,
        );
        let block = height
            .unwrap_or_else(|| rows.iter().sum::<f32>() + rg * rows.len().saturating_sub(1) as f32);
        let ys = positions_aligned(
            &rows,
            rg,
            0.0,
            block,
            s.align_content,
            s.align_content_safe(),
            false,
            s.writing_mode,
            s.direction,
        );
        let (mut first, mut last) = (usize::MAX, 0);
        for (n, (i, r)) in self.items.iter().zip(&mut self.rects).enumerate() {
            r.y = *ys.get(i.y).ok_or(Refusal::Overflow)?;
            r.height = span_size(&rows, i.y, i.row.span, rg);
            let m = q.at(n, r.width, Some(r.height)).ok_or(Refusal::Missing)?;
            if i.y < first {
                first = i.y;
                self.first = Some(r.y + m.first)
            }
            if i.y >= last {
                last = i.y;
                self.last = Some(r.y + m.last)
            }
        }
        Ok(block)
    }
}
