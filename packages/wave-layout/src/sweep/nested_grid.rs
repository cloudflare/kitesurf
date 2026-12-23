// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A grid keeps the last question per item: either the row trial the kernel kept or its
//! final question. Rebuild that space at placement, not a guess from the rounded rectangle.

use super::{Adapter, ItemSize, Items};
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, OofStaticPosition};
use crate::geometry::{Direction, LogicalSize, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, PositionKind};
use crate::sweep::grid::{align_of, Grid, ItemSize as GridSize, ItemSizes};

pub(in crate::sweep) fn intrinsic_space(
    parent: &ConstraintSpace,
    block: Option<f32>,
) -> ConstraintSpace {
    let mut space = parent.clone();
    space.pct_inline = None;
    space.pct_block = block;
    space.annotation_space = 0.0;
    space.orthogonal = false;
    space.ignore_preferred_inline = false;
    space
}

#[derive(Clone, Copy)]
pub(in crate::sweep) struct Question {
    pub inline: f32,
    pub area: (f32, f32),
    pub block: Option<f32>,
    pub block_definite: bool,
}

impl Question {
    pub(in crate::sweep) fn space(
        &self,
        parent: &ConstraintSpace,
        style: &BoxStyle,
    ) -> ConstraintSpace {
        let mut space = intrinsic_space(parent, self.block.map(|_| self.area.1));
        space.writing_mode = WritingMode::HorizontalTb;
        space.direction = style.direction;
        space.is_new_bfc = true;
        space.fragmentainer_offset = 0.0;
        space.bfc_inline_offset = 0.0;
        space.subgrid_cols = None;
        space.subgrid_rows = None;
        space.subgrid_gaps = None;
        space.available = LogicalSize {
            inline: self.inline,
            block: self.block.unwrap_or(0.0),
        };
        space.pct_inline = Some(self.area.0);
        space.fixed_inline = Some(self.inline);
        space.used_inline = Some(self.inline);
        space.fixed_block = self.block;
        space.used_block = self.block.filter(|_| self.block_definite);
        space.definite_block = space.used_block.is_some();
        if space.definite_block {
            space.pct_block = self.block;
        }
        space
    }
}

#[derive(Default)]
pub(super) struct Scratch {
    kernel: Grid,
    last: Vec<Option<(Question, bool)>>,
}

struct Questions<'s, 'i, 'a, 'r> {
    items: &'s mut Items<'i, 'a, 'r>,
    last: &'s mut [Option<(Question, bool)>],
    parent: ConstraintSpace,
}

impl ItemSizes for Questions<'_, '_, '_, '_> {
    fn style(&self, n: usize) -> &BoxStyle {
        self.items.children[n].style
    }

    fn is_replaced(&self, n: usize) -> bool {
        self.items.children[n].node.kind == BoxKind::Replaced
    }

    fn is_table(&self, n: usize) -> bool {
        matches!(
            self.items.children[n].node.kind,
            BoxKind::Table | BoxKind::AnonymousTableWrapper
        )
    }

    fn is_grid(&self, n: usize) -> bool {
        self.items.children[n].node.kind == BoxKind::Grid
    }

    fn reads_height(&self, n: usize) -> bool {
        self.last[n].is_none_or(|(_, reads)| reads)
    }

    fn intrinsic(&mut self, n: usize, block: Option<f32>) -> (f32, f32) {
        let space = intrinsic_space(&self.parent, block);
        if let Some(widths) = self.items.widths(n, &space) {
            return widths;
        }
        let id = self.items.children[n].id;
        let sizes = self.items.sweep.context().measure_intrinsic(id, &space);
        (sizes.min_content, sizes.max_content)
    }

    fn at(
        &mut self,
        n: usize,
        inline: f32,
        area: (f32, f32),
        block: Option<f32>,
        block_definite: bool,
    ) -> Option<GridSize> {
        let question = Question {
            inline,
            area,
            block,
            block_definite,
        };
        let space = question.space(&self.parent, self.style(n));
        self.items.sweep.records.stats.at += 1;
        let answer = self
            .items
            .answer(n, inline, space.used_block, &space, false);
        self.last[n] = Some((question, answer.reads_height));
        let size = answer.size;
        Some(GridSize {
            inline: answer.inline,
            block: size.block,
            first: size.first.or(size.last).unwrap_or(size.block),
            last: size.last.or(size.first).unwrap_or(size.block),
        })
    }
}

// Outside a containing grid, a start-aligned positioned child starts at the content
// origin regardless of its tracks. Other alignments need the child's measured size.
fn at_origin(grid: &BoxStyle, child: &BoxStyle) -> bool {
    let containing = if child.position == PositionKind::Fixed {
        grid.is_fixed_cb()
    } else {
        grid.is_abs_cb()
    };
    let (x, _, y, _) = align_of(child, grid);
    let starts = |a| matches!(a, AlignValue::Start | AlignValue::Stretch);
    !containing && grid.direction == Direction::Ltr && starts(x) && starts(y)
}

impl Adapter for Scratch {
    fn positioned(&self, items: &mut Items<'_, '_, '_>) {
        items.positioned(std::iter::repeat(OofStaticPosition {
            x: items.used.edge_left,
            y: items.used.edge_top,
            ..OofStaticPosition::default()
        }));
    }

    fn layout(&mut self, items: &mut Items<'_, '_, '_>) -> Option<ItemSize> {
        let count = items.live.len();
        let style = items.style;
        if !items.children[count..]
            .iter()
            .all(|c| at_origin(style, c.style))
        {
            return None;
        }
        let used = items.used;
        self.last.clear();
        self.last.resize(count, None);
        let parent = ConstraintSpace::for_viewport(
            used.width,
            used.height.unwrap_or(0.0),
            WritingMode::HorizontalTb,
            style.direction,
            items.space.quirks_mode,
        );
        let mut q = Questions {
            items,
            last: &mut self.last,
            parent,
        };
        let block = self
            .kernel
            .run(style, used.width, used.height, count, &mut q)
            .ok()?;
        for (i, &rect) in self.kernel.rects.iter().enumerate() {
            let (question, _) = q.last[i]?;
            let space = question.space(&q.parent, q.style(i));
            let mut rect = rect;
            rect.x += used.edge_left;
            rect.y += used.edge_top;
            let margins = self.kernel.margins.get(i).copied();
            if !q
                .items
                .place(i, question.inline, space.used_block, &space, rect, margins)?
            {
                break;
            }
        }
        Some(ItemSize {
            block: block + used.edges_y,
            first: self.kernel.first.map(|v| v + used.edge_top),
            last: self.kernel.last.map(|v| v + used.edge_top),
        })
    }
}
