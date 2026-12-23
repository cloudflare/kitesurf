// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A grid keeps the last question per item: either the row trial the kernel kept or its
//! final question. Rebuild that space at placement, not a guess from the rounded rectangle.

use super::{children, Adapter, Child, ItemSize, Items, Sweep};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, OofStaticPosition};
use crate::fc::block::style_uses_room;
use crate::fc::grid::track_pct;
use crate::geometry::{Direction, IntrinsicSizes, LogicalSize, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, GridTrackList, LengthPctAuto, PositionKind};
use crate::sweep::flex::intrinsic_keyword;
use crate::sweep::grid::{align_of, Grid, ItemSize as GridSize, ItemSizes};
use crate::sweep::table::TableScratch;
use crate::sweep::{intrinsic, replaced};
use crate::BoxId;

#[derive(Default)]
pub(in crate::sweep) struct Containers {
    grids: Vec<Grid>,
    table: TableScratch,
}

impl intrinsic::Containers for Containers {
    fn table<'a, 's, 'f, 'c, 'd>(
        &mut self,
        walk: &mut intrinsic::Walk<'a, 's, 'f, 'c, 'd>,
        node: wave_dom::NodeId,
        space: &ConstraintSpace,
    ) -> Option<IntrinsicSizes> {
        let layout = walk.layout()?;
        let boxes = layout.boxes;
        let id = layout.box_id(node)?;
        let doc = walk.doc();
        super::table::intrinsic_for(walk, boxes, doc, id, space, &mut self.table)
    }

    fn grid<'a, 's, 'f, 'c, 'd>(
        &mut self,
        walk: &mut intrinsic::Walk<'a, 's, 'f, 'c, 'd>,
        node: wave_dom::NodeId,
        space: &ConstraintSpace,
    ) -> Option<IntrinsicSizes> {
        grid_intrinsic_in(walk, node, space, &mut self.grids)
    }
}

struct WalkGridWidths<'w, 'a, 's, 'f, 'c, 'd> {
    walk: &'w mut intrinsic::Walk<'a, 's, 'f, 'c, 'd>,
    children: &'w [Child<'a>],
    parent: ConstraintSpace,
    failed: bool,
}

impl ItemSizes for WalkGridWidths<'_, '_, '_, '_, '_, '_> {
    fn style(&self, n: usize) -> &BoxStyle {
        self.children[n].style
    }

    fn is_replaced(&self, n: usize) -> bool {
        self.children[n].node.kind == BoxKind::Replaced
    }

    fn is_table(&self, n: usize) -> bool {
        matches!(
            self.children[n].node.kind,
            BoxKind::Table | BoxKind::AnonymousTableWrapper
        )
    }

    fn is_grid(&self, n: usize) -> bool {
        self.children[n].node.kind == BoxKind::Grid
    }

    fn reads_height(&self, _n: usize) -> bool {
        false
    }

    fn intrinsic(&mut self, n: usize, block: Option<f32>) -> (f32, f32) {
        let space = intrinsic_space(&self.parent, block);
        let Some(node) = self.children[n].node.node_id else {
            self.failed = true;
            return (0.0, 0.0);
        };
        match self.walk.at_node(node, &space) {
            Ok(sizes) => (sizes.min_content, sizes.max_content),
            Err(_) => {
                self.failed = true;
                (0.0, 0.0)
            }
        }
    }

    fn table_widest(&mut self, n: usize, block: Option<f32>) -> Option<f32> {
        if self.is_table(n) {
            Some(self.intrinsic(n, block).1)
        } else {
            None
        }
    }

    fn at(
        &mut self,
        _n: usize,
        _inline: f32,
        _area: (f32, f32),
        _block: Option<f32>,
        _block_definite: bool,
    ) -> Option<GridSize> {
        None
    }
}

fn grid_intrinsic_in<'a, 's, 'f, 'c, 'd>(
    walk: &mut intrinsic::Walk<'a, 's, 'f, 'c, 'd>,
    node: wave_dom::NodeId,
    space: &ConstraintSpace,
    grids: &mut Vec<Grid>,
) -> Option<IntrinsicSizes> {
    let layout = walk.layout()?;
    let boxes = layout.boxes;
    let id = layout.box_id(node)?;
    let style = boxes.style(id)?;
    let mut kids = Vec::new();
    let count = children(boxes, id, &mut kids)?;
    let mut grid = grids.pop().unwrap_or_default();
    let (result, failed) = {
        let mut q = WalkGridWidths {
            walk,
            children: &kids,
            parent: space.clone(),
            failed: false,
        };
        let result = grid.intrinsic(style, count, &mut q);
        (result, q.failed)
    };
    grids.push(grid);
    if failed {
        return None;
    }
    result.ok().map(|(min, max)| IntrinsicSizes {
        min_content: min,
        max_content: max,
    })
}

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
    grids: Vec<Grid>,
}

struct Questions<'s, 'i, 'a, 'r> {
    items: &'s mut Items<'i, 'a, 'r>,
    last: &'s mut [Option<(Question, bool)>],
    parent: ConstraintSpace,
    grids: &'s mut Vec<Grid>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(in crate::sweep) struct IntrinsicKey {
    id: BoxId,
    block: Option<u32>,
    pct_block: Option<u32>,
    fixed_block: Option<u32>,
    available_block: u32,
    flags: u32,
}

impl IntrinsicKey {
    fn new(id: BoxId, block: Option<f32>, space: &ConstraintSpace) -> Self {
        let flags = u32::from(space.definite_block)
            | (u32::from(space.ignore_preferred_inline) << 1)
            | (u32::from(space.quirks_mode) << 2)
            | (u32::from(space.direction == Direction::Rtl) << 3)
            | ((space.writing_mode as u32) << 4);
        Self {
            id,
            block: block.map(f32::to_bits),
            pct_block: space.pct_block.map(f32::to_bits),
            fixed_block: space.fixed_block.map(f32::to_bits),
            available_block: space.available.block.to_bits(),
            flags,
        }
    }
}

fn room_free(boxes: &BoxTree, id: BoxId) -> bool {
    let Some(node) = boxes.get(id) else {
        return false;
    };
    if style_uses_room(boxes.style_by_id(node.style_id)) {
        return false;
    }
    match node.kind {
        BoxKind::Text => true,
        BoxKind::Replaced => false,
        _ => boxes.children(id).all(|child| room_free(boxes, child)),
    }
}

/// Whether there is a grid in a box. The width of a flex container around one can differ from what
/// the old engine finds, so those questions stay with the old engine.
fn holds_grid(boxes: &BoxTree, id: BoxId) -> bool {
    boxes.children(id).any(|child| {
        boxes
            .get(child)
            .is_some_and(|node| node.kind == BoxKind::Grid)
            || holds_grid(boxes, child)
    })
}

/// The min-content and max-content widths of an item from the sweep's own kernels.
pub(super) fn widths_for<'a, 'r>(
    sweep: &mut Sweep<'a, 'r>,
    child: Child<'a>,
    space: &ConstraintSpace,
) -> Option<(f32, f32)> {
    if let (BoxKind::Replaced, Some(node)) = (child.node.kind, child.node.node_id) {
        if let Ok(meta) = replaced::meta(sweep.doc, node, child.style, sweep.finder.text) {
            return Some(replaced::intrinsic(child.style, &meta, space));
        }
    }
    let own = [
        child.style.width,
        child.style.min_width,
        child.style.max_width,
    ];
    let measures = match child.node.kind {
        BoxKind::Block => true,
        BoxKind::Flex => {
            !own.into_iter().any(intrinsic_keyword)
                && !holds_grid(sweep.islands.layout.boxes, child.id)
        }
        _ => false,
    };
    if let (true, Some(node)) = (measures, child.node.node_id) {
        let layout = sweep.islands.layout;
        let widths = &mut sweep.work.widths;
        let containers = &mut sweep.work.containers;
        let table_columns = &mut sweep.work.table_columns;
        if let Ok(size) = intrinsic::widths_with(
            sweep.doc,
            sweep.styles,
            sweep.finder,
            widths,
            Some(intrinsic::Host {
                layout,
                containers,
                table_columns: Some(table_columns),
            }),
            node,
            space,
        ) {
            return Some((size.min_content, size.max_content));
        }
    }
    if matches!(
        child.node.kind,
        BoxKind::Table | BoxKind::AnonymousTableWrapper
    ) {
        let layout = sweep.islands.layout;
        let boxes = layout.boxes;
        let doc = sweep.doc;
        let mut scratch = TableScratch::default();
        let mut host = super::table::SweepHost { sweep };
        if let Some(size) =
            super::table::intrinsic_for(&mut host, boxes, doc, child.id, space, &mut scratch)
        {
            return Some((size.min_content, size.max_content));
        }
    }
    None
}

/// Whether a percentage in the grid's own height, limits or rows takes the height around it.
fn reads_block_basis(style: &BoxStyle) -> bool {
    [style.height, style.min_height, style.max_height]
        .into_iter()
        .any(LengthPctAuto::has_percentage)
        || match &style.grid_template_rows {
            GridTrackList::Tracks(rows) => rows.iter().any(track_pct),
            _ => true,
        }
}

fn grid_intrinsic<'a, 'r>(
    sweep: &mut Sweep<'a, 'r>,
    child: Child<'a>,
    space: &ConstraintSpace,
    grids: &mut Vec<Grid>,
) -> Option<(f32, f32)> {
    let boxes = sweep.islands.layout.boxes;
    let mut kids = Vec::new();
    let count = children(boxes, child.id, &mut kids)?;
    let mut grid = grids.pop().unwrap_or_default();
    let result = {
        let mut q = GridWidths {
            sweep,
            children: &kids,
            parent: space.clone(),
            grids,
        };
        grid.intrinsic(child.style, count, &mut q)
    };
    grids.push(grid);
    result.ok()
}

fn intrinsic_widths<'a, 'r>(
    sweep: &mut Sweep<'a, 'r>,
    child: Child<'a>,
    block: Option<f32>,
    parent: &ConstraintSpace,
    grids: &mut Vec<Grid>,
) -> (f32, f32) {
    let space = intrinsic_space(parent, block);
    let boxes: &'a BoxTree = sweep.islands.layout.boxes;
    let key = (!space.quirks_mode && room_free(boxes, child.id))
        .then(|| IntrinsicKey::new(child.id, block, &space));
    if let Some(key) = key {
        if let Some(&widths) = sweep.work.intrinsic.get(&key) {
            return widths;
        }
    }
    sweep.records.stats.intrinsic += 1;
    let widths = if child.node.kind == BoxKind::Grid
        && (block.is_none() || !reads_block_basis(child.style))
    {
        grid_intrinsic(sweep, child, &intrinsic_space(parent, None), grids)
    } else {
        None
    };
    let widths = match widths.or_else(|| widths_for(sweep, child, &space)) {
        Some(widths) => widths,
        None => {
            sweep.records.stats.live_intrinsic += 1;
            let sizes = sweep.context().measure_intrinsic(child.id, &space);
            (sizes.min_content, sizes.max_content)
        }
    };
    if let Some(key) = key {
        sweep.work.intrinsic.insert(key, widths);
    }
    widths
}

struct GridWidths<'s, 'a, 'r> {
    sweep: &'s mut Sweep<'a, 'r>,
    children: &'s [Child<'a>],
    parent: ConstraintSpace,
    grids: &'s mut Vec<Grid>,
}

impl ItemSizes for GridWidths<'_, '_, '_> {
    fn style(&self, n: usize) -> &BoxStyle {
        self.children[n].style
    }

    fn is_replaced(&self, n: usize) -> bool {
        self.children[n].node.kind == BoxKind::Replaced
    }

    fn is_table(&self, n: usize) -> bool {
        matches!(
            self.children[n].node.kind,
            BoxKind::Table | BoxKind::AnonymousTableWrapper
        )
    }

    fn is_grid(&self, n: usize) -> bool {
        self.children[n].node.kind == BoxKind::Grid
    }

    fn reads_height(&self, _n: usize) -> bool {
        false
    }

    fn intrinsic(&mut self, n: usize, block: Option<f32>) -> (f32, f32) {
        intrinsic_widths(
            self.sweep,
            self.children[n],
            block,
            &self.parent,
            self.grids,
        )
    }

    fn table_widest(&mut self, n: usize, block: Option<f32>) -> Option<f32> {
        if self.is_table(n) {
            Some(self.intrinsic(n, block).1)
        } else {
            None
        }
    }

    fn at(
        &mut self,
        _n: usize,
        _inline: f32,
        _area: (f32, f32),
        _block: Option<f32>,
        _block_definite: bool,
    ) -> Option<GridSize> {
        None
    }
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
        intrinsic_widths(
            self.items.sweep,
            self.items.children[n],
            block,
            &self.parent,
            self.grids,
        )
    }

    fn table_widest(&mut self, n: usize, block: Option<f32>) -> Option<f32> {
        if self.is_table(n) {
            Some(self.intrinsic(n, block).1)
        } else {
            None
        }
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
        let Scratch {
            kernel,
            last,
            grids,
        } = self;
        last.clear();
        last.resize(count, None);
        let parent = ConstraintSpace::for_viewport(
            used.width,
            used.height.unwrap_or(0.0),
            WritingMode::HorizontalTb,
            style.direction,
            items.space.quirks_mode,
        );
        let mut q = Questions {
            items,
            last,
            parent,
            grids,
        };
        let block = kernel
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
        let content = if style.has_size_containment() && style.height.is_auto() {
            style.contain_intrinsic_block(style.writing_mode)
        } else {
            block
        };
        Some(ItemSize {
            block: content + used.edges_y,
            first: self.kernel.first.map(|v| v + used.edge_top),
            last: self.kernel.last.map(|v| v + used.edge_top),
        })
    }
}
