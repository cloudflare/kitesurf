// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A table lays out its cells, rows, groups and captions as items of the table kernel. Cells and
//! captions are asked through `Items::answer`; rows and groups get records of their own from the
//! kernel's rectangles. The records are written in one pass in document order by `emit`.

use super::{copy_at, set_at, Adapter, Answer, CellLine, Child, Given, ItemSize, Items, Nested};
use crate::sweep::flow::resolve;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::table::{cell_border, edges, padding_edges, spanned_size, table_edges, CellPlan, Run};
use crate::geometry::{Direction, IntrinsicSizes, PhysicalEdges, PhysicalRect, WritingMode};
use crate::style_extract::{
    BorderCollapse, BoxSizing, BoxStyle, LengthPctAuto, TableLayoutMode, VerticalAlign,
};
use crate::sort::stable_by;
use crate::sweep::record::{BlockRecord, NO_BASELINE, RECORD_ANONYMOUS, RECORD_POSITIONED};
use crate::sweep::width_store;
use crate::sweep::table::{
    ask, layout, refusal_name, Ask, ItemSize as KernelSize, ItemSizes, Kind, Refusal, TableOut,
    TableParts, TableScratch,
};
use crate::BoxId;
use wave_dom::Document;

pub(in crate::sweep) trait TableHost {
    fn cell_widths(
        &mut self,
        id: BoxId,
        node: wave_dom::NodeId,
        space: &ConstraintSpace,
    ) -> Result<(f32, f32), ()>;
    fn save_columns(&mut self, _id: BoxId, _columns: crate::fc::table::Columns) {}
}

impl<'a, 's, 'f, 'c, 'd> TableHost for crate::sweep::intrinsic::Walk<'a, 's, 'f, 'c, 'd> {
    fn cell_widths(
        &mut self,
        _id: BoxId,
        node: wave_dom::NodeId,
        space: &ConstraintSpace,
    ) -> Result<(f32, f32), ()> {
        self.cell_widths_at(node, space).map_err(|_| ())
    }

    fn save_columns(&mut self, id: BoxId, columns: crate::fc::table::Columns) {
        self.save_columns(id, columns);
    }
}

pub(in crate::sweep) struct SweepHost<'a, 'r, 'w> {
    pub sweep: &'w mut super::super::Sweep<'a, 'r>,
}

impl TableHost for SweepHost<'_, '_, '_> {
    fn cell_widths(
        &mut self,
        id: BoxId,
        node: wave_dom::NodeId,
        space: &ConstraintSpace,
    ) -> Result<(f32, f32), ()> {
        let sweep = &mut *self.sweep;
        let (sizes, line, _) = crate::sweep::intrinsic::cell_widths(
            sweep.doc,
            sweep.styles,
            sweep.finder,
            &mut *sweep.store,
            node,
            space,
        )
        .map_err(|_| ())?;
        if let Some(((start, len), first)) = line {
            sweep
                .work
                .cell_lines
                .insert(id, CellLine { first, start, len });
        }
        Ok((sizes.min_content, sizes.max_content))
    }

    fn save_columns(&mut self, id: BoxId, columns: crate::fc::table::Columns) {
        self.sweep.work.table_columns.insert(id, columns);
    }
}

struct TableItems<'w, 'a, H> {
    host: &'w mut H,
    boxes: &'a BoxTree,
    parts: &'w TableParts,
    fallback: &'a BoxStyle,
    parent: ConstraintSpace,
    failed: bool,
}

impl<H: TableHost> ItemSizes for TableItems<'_, '_, H> {
    fn style(&self, item: usize) -> &BoxStyle {
        self.parts
            .items
            .get(item)
            .and_then(|&id| self.boxes.style(id))
            .unwrap_or(self.fallback)
    }

    fn intrinsic(&mut self, item: usize) -> (f32, f32) {
        if item >= self.parts.cells.len() {
            self.failed = true;
            return (0.0, 0.0);
        }
        let Some(&id) = self.parts.items.get(item) else {
            self.failed = true;
            return (0.0, 0.0);
        };
        let Some(node) = self.boxes.get(id).and_then(|node| node.node_id) else {
            self.failed = true;
            return (0.0, 0.0);
        };
        match self.host.cell_widths(id, node, &self.parent) {
            Ok(sizes) => sizes,
            Err(()) => {
                self.failed = true;
                (0.0, 0.0)
            }
        }
    }

    fn at(&mut self, _item: usize, _inline: f32, _block: Option<f32>) -> KernelSize {
        KernelSize::default()
    }
}

pub(in crate::sweep) fn intrinsic_for(
    host: &mut impl TableHost,
    boxes: &BoxTree,
    doc: &Document,
    id: BoxId,
    space: &ConstraintSpace,
    scratch: &mut TableScratch,
) -> Option<IntrinsicSizes> {
    let style = boxes.style(id)?;
    if space.quirks_mode
        || style.direction != Direction::Ltr
        || style.writing_mode.is_vertical()
        || crate::fc::block::style_uses_room(style)
        || (style.table_layout() == TableLayoutMode::Fixed
            && crate::fc::table::width_is_definite(style.width))
        || boxes.children(id).any(|child| {
            boxes
                .get(child)
                .is_some_and(|n| n.kind == BoxKind::TableCaption)
        })
    {
        return None;
    }
    let parts = TableParts::new(boxes, Some(doc), id)?;
    if !parts.captions.is_empty() {
        return None;
    }
    let room = |id: BoxId| {
        boxes
            .style(id)
            .is_some_and(crate::fc::block::style_uses_room)
    };
    let percent = |value: LengthPctAuto| {
        value.has_percentage() || matches!(value, LengthPctAuto::CalcSize { .. })
    };
    if parts.items.iter().any(|&id| room(id))
        || parts.col_auto.iter().any(|&value| percent(value))
        || parts.col_fixed.iter().any(|&value| percent(value))
    {
        return None;
    }
    let ask = ask(space, style, false);
    let input = parts.input(style, ask);
    let (result, failed) = {
        let mut sizes = TableItems {
            host,
            boxes,
            parts: &parts,
            fallback: style,
            parent: space.clone(),
            failed: false,
        };
        let result = crate::sweep::table::intrinsic_with_columns(&input, &mut sizes, scratch);
        (result, sizes.failed)
    };
    if failed {
        return None;
    }
    let (min_b, max_b, columns) = result;
    host.save_columns(parts.table, columns);
    let (border, padding, _, _) = table_edges(style, parts.collapsed.as_ref(), ask.basis);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let own_border = edges(style.border);
    let own_padding = padding_edges(style, ask.basis);
    let subtract = if style.border_collapse() == BorderCollapse::Collapse {
        own_border[1] + own_border[3] + own_padding[1] + own_padding[3]
    } else {
        bp
    };
    let to_content = |value: f32| match style.box_sizing {
        BoxSizing::BorderBox => (value.max(0.0) - bp).max(0.0),
        BoxSizing::ContentBox => value.max(0.0),
    };
    let mut min = (min_b - subtract).max(0.0);
    let mut max = (max_b - subtract).max(0.0);
    let floor = min;
    let explicit = if style.width.has_percentage() {
        None
    } else {
        style
            .width
            .resolve(Some(ask.basis))
            .filter(|v| v.is_finite())
    };
    if let Some(raw) = explicit {
        let content = to_content(raw);
        min = min.max(content);
        max = max.max(min);
    }
    let min_w = if style.min_width().has_percentage() {
        0.0
    } else {
        style
            .min_width()
            .resolve(Some(ask.basis))
            .filter(|v| v.is_finite())
            .map(to_content)
            .unwrap_or(0.0)
            .max(0.0)
    };
    let max_w = if style.max_width().has_percentage() {
        f32::INFINITY
    } else {
        style
            .max_width()
            .resolve(Some(ask.basis))
            .filter(|v| v.is_finite())
            .map(to_content)
            .unwrap_or(f32::INFINITY)
            .max(min_w)
    };
    let max_w = max_w.max(floor);
    min = min.max(min_w).min(max_w).max(min_w);
    max = max.max(min).min(max_w).max(min);
    Some(IntrinsicSizes {
        min_content: min.max(0.0),
        max_content: max.max(min).max(0.0),
    })
}

#[derive(Default)]
pub(super) struct Scratch {
    parts: Option<TableParts>,
    kernel: TableScratch,
    out: TableOut,
    last: Vec<Option<Question>>,
    /// The height of each item from its question without a block size, for vertical-align.
    natural: Vec<f32>,
    emit: Emit,
    laid: Vec<CellPlan>,
    zeros: Vec<f32>,
    chosen: Option<f32>,
    refused: Option<&'static str>,
}

#[derive(Clone, Copy)]
struct Question {
    inline: f32,
    block: Option<f32>,
    /// The trial answer is the final one, so the last pass asks nothing of the item.
    settled: bool,
}

/// The lists that emit and cell_shifts fill, kept between tables.
#[derive(Default)]
struct Emit {
    order: Vec<usize>,
    index: Vec<u32>,
    ends: Vec<u32>,
    rows_of: Vec<usize>,
    shifts: Vec<f32>,
    baseline_of: Vec<f32>,
    row_baseline: Vec<f32>,
    borders: Vec<(u32, PhysicalEdges)>,
}

struct Questions<'s, 'i, 'a, 'r> {
    items: &'s mut Items<'i, 'a, 'r>,
    parts: &'s TableParts,
    laid: &'s [CellPlan],
    last: &'s mut [Option<Question>],
    natural: &'s mut [f32],
    parent: &'s ConstraintSpace,
    caption_basis: f32,
}

fn item_edges(
    parts: &TableParts,
    laid: &[CellPlan],
    item: usize,
    style: &BoxStyle,
    caption_basis: f32,
) -> (BoxId, [f32; 4], [f32; 4]) {
    if let Some(plan) = laid.get(item) {
        return (plan.cell.box_id, plan.padding, plan.border);
    }
    let id = copy_at(&parts.items, item, parts.table);
    (id, padding_edges(style, caption_basis), edges(style.border))
}

#[inline(never)]
fn leaf_space(
    items: &mut Items<'_, '_, '_>,
    style: &BoxStyle,
    id: BoxId,
    inline: f32,
    padding: [f32; 4],
    border: [f32; 4],
    parent: &ConstraintSpace,
    caption_basis: f32,
) -> ConstraintSpace {
    let boxes = items.sweep.islands.layout.boxes;
    let mut ctx = items.sweep.context();
    let mut run = Run {
        ctx: &mut ctx,
        boxes,
        space: parent,
        table_mode: WritingMode::HorizontalTb,
        table_dir: style.direction,
        percent_basis: caption_basis,
        exclusions: ExclusionSpace::new(),
    };
    run.leaf_space(id, inline, padding, border)
}

impl<'s, 'i, 'a, 'r> Questions<'s, 'i, 'a, 'r> {
    fn child_style(&self, item: usize) -> &'a BoxStyle {
        self.items
            .children
            .get(item)
            .map_or(self.items.style, |child| child.style)
    }

    fn edges(&self, item: usize) -> (BoxId, [f32; 4], [f32; 4]) {
        item_edges(
            self.parts,
            self.laid,
            item,
            self.child_style(item),
            self.caption_basis,
        )
    }

    fn leaf(&mut self, item: usize, inline: f32) -> ConstraintSpace {
        let (id, padding, border) = self.edges(item);
        let style = self.child_style(item);
        let (parent, caption_basis) = (self.parent, self.caption_basis);
        leaf_space(
            self.items,
            style,
            id,
            inline,
            padding,
            border,
            parent,
            caption_basis,
        )
    }
}

impl ItemSizes for Questions<'_, '_, '_, '_> {
    fn style(&self, item: usize) -> &BoxStyle {
        self.child_style(item)
    }

    fn intrinsic(&mut self, item: usize) -> (f32, f32) {
        let Some(&id) = self.parts.items.get(item) else {
            return (0.0, 0.0);
        };
        let node = self
            .items
            .children
            .get(item)
            .and_then(|child| child.node.node_id);
        let cells = self.parts.cells.len();
        let fast = {
            let sweep = &mut *self.items.sweep;
            node.and_then(|node| {
                if item < cells {
                    let result = crate::sweep::intrinsic::cell_widths(
                        sweep.doc,
                        sweep.styles,
                        sweep.finder,
                        &mut *sweep.store,
                        node,
                        self.parent,
                    );
                    if let Err(reason) = &result {
                        sweep.store.note_refusal(8, *reason);
                    }
                    result.ok().map(|(sizes, line, _)| {
                        if let Some(((start, len), first)) = line {
                            sweep
                                .work
                                .cell_lines
                                .insert(id, CellLine { first, start, len });
                        }
                        sizes
                    })
                } else {
                    Some(sweep.intrinsic_widths(node, self.parent))
                }
            })
        };
        let sizes = fast.unwrap_or_else(|| {
            self.items
                .sweep
                .tally_old("widths", id, || "cell".to_string());
            let (mut ctx, store) = self.items.sweep.context_and_store();
            width_store::old_measure(store, &mut ctx, id, node, self.parent, item < cells)
        });
        (sizes.min_content, sizes.max_content)
    }

    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> KernelSize {
        let space = self.leaf(item, inline);
        let (id, padding, border) = self.edges(item);
        let inset = padding[1] + padding[3] + border[1] + border[3];
        let content = (inline - inset).max(0.0);
        let given = Given::new(id, &space, content, block);
        let mut fast = None;
        if item < self.parts.cells.len() && matches!(self.items.live.get(item), Some(None)) {
            let line = self.items.sweep.work.cell_lines.get(&id).copied();
            let child = self.items.children.get(item).copied();
            let plan = self.laid.get(item).map(|laid| (laid.padding, laid.border));
            if let (Some(line), Some(child), Some((p, b))) = (line, child, plan) {
                if let Some(node) = child.node.node_id {
                    let parent = self.items.parent;
                    let sweep = &mut *self.items.sweep;
                    let mut used = resolve(child.style, content, self.parent.pct_block);
                    used.width = content;
                    used.height = block;
                    if block.is_some() {
                        used.min_height = 0.0;
                        used.max_height = f32::INFINITY;
                    }
                    used.edge_left = b[3] + p[3];
                    used.edge_top = b[0] + p[0];
                    used.top_parts = (b[0], p[0]);
                    used.edges_x = p[1] + p[3] + b[1] + b[3];
                    used.edges_y = p[0] + p[2] + b[0] + b[2];
                    used.has_top_edge = b[0] != 0.0 || p[0] != 0.0;
                    used.has_bottom_edge = b[2] != 0.0 || p[2] != 0.0;
                    let style_id = sweep.doc.element(node).and_then(|el| sweep.styles.of(el));
                    let start = sweep.records.mark();
                    let record = style_id
                        .and_then(|style_id| sweep.plain_cell(node, style_id, parent, used, line));
                    if let Some(record) = record {
                        let end = sweep.records.mark();
                        let (w, h, first, last) = sweep
                            .records
                            .blocks
                            .get(record)
                            .map_or((0.0, 0.0, NO_BASELINE, NO_BASELINE), |r| {
                                (r.width, r.height, r.first_baseline, r.last_baseline)
                            });
                        let answer = Answer {
                            inline: w,
                            size: ItemSize {
                                block: h,
                                first: (!first.is_nan()).then_some(first),
                                last: (!last.is_nan()).then_some(last),
                            },
                            reads_height: false,
                        };
                        set_at(
                            self.items.live,
                            item,
                            Some(Nested {
                                start,
                                end,
                                given,
                                answer,
                                complete: true,
                                order: child.order,
                            }),
                        );
                        fast = Some(answer);
                    }
                }
            }
        }
        let answer = fast.unwrap_or_else(|| self.items.answer(item, content, block, &space, false));
        if block.is_none() {
            set_at(self.natural, item, answer.size.block);
        }
        let settled = self
            .items
            .live
            .get(item)
            .and_then(|live| live.as_ref())
            .is_some_and(|live| live.complete && live.given == given);
        set_at(
            self.last,
            item,
            Some(Question {
                inline,
                block,
                settled,
            }),
        );
        KernelSize {
            block: answer.size.block,
            first_baseline: answer.size.first,
            last_baseline: answer.size.last,
        }
    }
}

#[inline(never)]
fn build_laid(
    boxes: &BoxTree,
    parts: &TableParts,
    zeros: &[f32],
    sx: f32,
    caption_basis: f32,
    laid: &mut Vec<CellPlan>,
) {
    laid.clear();
    for cell in &parts.structure.cells {
        let Some(cell_style) = boxes.style(cell.box_id) else {
            continue;
        };
        let width = spanned_size(
            zeros,
            &parts.structure.collapsed_cols,
            cell.col,
            cell.col_span,
            sx,
        );
        let border = cell_border(cell_style, parts.collapsed.as_ref(), cell);
        let padding = padding_edges(cell_style, caption_basis);
        laid.push(CellPlan {
            cell: *cell,
            natural: 0.0,
            content: 0.0,
            line: None,
            padding,
            border,
            width,
            frag: None,
        });
    }
}

#[inline(never)]
fn run_kernel(
    items: &mut Items<'_, '_, '_>,
    parts: &TableParts,
    laid: &[CellPlan],
    last: &mut [Option<Question>],
    natural: &mut [f32],
    parent: &ConstraintSpace,
    caption_basis: f32,
    style: &BoxStyle,
    ask: Ask,
    kernel: &mut TableScratch,
    out: &mut TableOut,
) -> Result<(), Refusal> {
    let input = parts.input(style, ask);
    let mut q = Questions {
        items,
        parts,
        laid,
        last,
        natural,
        parent,
        caption_basis,
    };
    layout(&input, &mut q, kernel, out)
}

#[inline(never)]
fn place_final(
    items: &mut Items<'_, '_, '_>,
    parts: &TableParts,
    laid: &[CellPlan],
    parent: &ConstraintSpace,
    last: &[Option<Question>],
    caption_basis: f32,
) {
    for (i, question) in last.iter().enumerate() {
        let Some(question) = question else { continue };
        if question.settled {
            continue;
        }
        let Some(&child) = items.children.get(i) else {
            continue;
        };
        let (id, padding, border) = if i < parts.cells.len() {
            let Some(plan) = laid.get(i) else {
                continue;
            };
            (plan.cell.box_id, plan.padding, plan.border)
        } else {
            item_edges(parts, laid, i, child.style, caption_basis)
        };
        let space = leaf_space(
            items,
            child.style,
            id,
            question.inline,
            padding,
            border,
            parent,
            caption_basis,
        );
        let inset = padding[1] + padding[3] + border[1] + border[3];
        let content = (question.inline - inset).max(0.0);
        items.answer(i, content, question.block, &space, true);
    }
}

impl Adapter for Scratch {
    fn prepare<'a>(
        &mut self,
        boxes: &'a BoxTree,
        doc: Option<&Document>,
        id: BoxId,
        out: &mut Vec<Child<'a>>,
    ) -> Option<usize> {
        let parts = TableParts::new(boxes, doc, id)?;
        out.clear();
        for (i, &item) in parts.items.iter().enumerate() {
            let node = boxes.get(item)?;
            let Some(&order) = parts.order.get(i) else {
                return None;
            };
            out.push(Child {
                id: item,
                node,
                style: boxes.style_by_id(node.style_id),
                order,
            });
        }
        self.parts = Some(parts);
        Some(out.len())
    }

    fn orders(&self) -> bool {
        false
    }

    fn inline(&self) -> Option<f32> {
        self.chosen
    }

    fn refused(&self) -> Option<&'static str> {
        self.refused
    }

    fn layout(&mut self, items: &mut Items<'_, '_, '_>) -> Option<ItemSize> {
        let Self {
            parts,
            kernel,
            out,
            last,
            natural,
            emit: emit_scratch,
            laid,
            zeros,
            chosen,
            refused,
        } = self;
        let parts = parts.as_ref()?;
        kernel.cached = items.sweep.work.table_columns.remove(&parts.table);
        let style = items.style;
        let is_item = items.space.used_inline.is_some();
        let ask = ask(items.space, style, is_item);
        let (border, padding, sx, _) = table_edges(style, parts.collapsed.as_ref(), ask.basis);
        let bp = border[1] + border[3] + padding[1] + padding[3];
        let caption_basis = ask.available + bp;
        let mut parent = ConstraintSpace::for_viewport(
            ask.basis.max(0.0),
            ask.pct_block.unwrap_or(0.0),
            WritingMode::HorizontalTb,
            style.direction,
            ask.quirks,
        );
        parent.pct_inline = Some(ask.basis);
        parent.pct_block = ask.pct_block;
        parent.fixed_inline = Some(ask.available);
        parent.available.inline = ask.available;
        zeros.clear();
        zeros.resize(parts.structure.cols, 0.0);
        build_laid(
            items.sweep.islands.layout.boxes,
            parts,
            zeros,
            sx,
            caption_basis,
            laid,
        );
        let count = parts.items.len();
        last.clear();
        last.resize(count, None);
        natural.clear();
        natural.resize(count, 0.0);
        if let Err(reason) = run_kernel(
            items,
            parts,
            laid,
            last,
            natural,
            &parent,
            caption_basis,
            style,
            ask,
            kernel,
            out,
        ) {
            *refused = Some(refusal_name(reason));
            return None;
        }
        // Final placement of the cells and captions: the same question, now with its records.
        place_final(items, parts, laid, &parent, last, caption_basis);
        emit(items, parts, out, laid, natural, emit_scratch);
        *chosen = Some(out.inline_size);
        Some(ItemSize {
            block: out.block_size,
            first: out.first_baseline,
            last: out.last_baseline,
        })
    }
}

/// Write the table's records in document order: new ones for groups and rows, and a copy of the
/// live range for a cell or a caption, with its parent and rectangle relative to its row.
#[inline(never)]
fn emit(
    items: &mut Items<'_, '_, '_>,
    parts: &TableParts,
    out: &TableOut,
    laid: &[CellPlan],
    natural: &[f32],
    scratch: &mut Emit,
) {
    let start = items.start;
    let table = items.parent;
    let children = items.children;
    let live: &[Option<Nested>] = items.live;
    cell_shifts(items, parts, laid, out, natural, scratch);
    let sweep = &mut *items.sweep;
    let order = &mut scratch.order;
    order.clear();
    order.extend(0..parts.items.len());
    stable_by(order, &mut |a: &usize, b: &usize| {
        copy_at(&parts.order, *a, usize::MAX).cmp(&copy_at(&parts.order, *b, usize::MAX))
    });
    let table_node = sweep.records.blocks.get(table).map(|b| b.node);
    let rects = &out.rects;
    let index = &mut scratch.index;
    index.clear();
    index.resize(parts.items.len(), u32::MAX);
    let ends = &mut scratch.ends;
    ends.clear();
    ends.resize(parts.items.len(), 0);
    let mut sorted = std::mem::take(&mut sweep.work.sorted);
    sorted.blocks.clear();
    sorted.paragraphs.clear();
    sorted.paragraph_overflows.clear();
    sorted.atomics.clear();
    sorted.atomic_ranges.clear();
    sorted.exclusions.clear();
    sorted.exclusion_ranges.clear();
    sorted.positioned.clear();
    sorted.margins.clear();
    sorted.captions.clear();
    sorted.borders.clear();
    let rows_of = &mut scratch.rows_of;
    rows_of.clear();
    rows_of.resize(parts.items.len(), usize::MAX);
    for &i in order.iter() {
        let rect = rects.get(i).copied().unwrap_or_default();
        let Some(&kind) = parts.kinds.get(i) else {
            continue;
        };
        if matches!(kind, Kind::Row | Kind::Group) {
            let Some(&child) = children.get(i) else {
                continue;
            };
            let (node, anonymous) = match child.node.node_id.or(table_node) {
                Some(node) => (node, child.node.node_id.is_none()),
                None => continue,
            };
            let (parent, origin) = if kind == Kind::Group {
                (table, PhysicalRect::default())
            } else {
                let row = copy_at(&parts.row_of, i, usize::MAX);
                let group = parts.rows.get(row).and_then(|row| row.group);
                match group.and_then(|g| index.get(g).map(|&at| (g, at))) {
                    Some((g, at)) if at != u32::MAX => {
                        (at, rects.get(g).copied().unwrap_or_default())
                    }
                    _ => (table, PhysicalRect::default()),
                }
            };
            let record = start.block + sorted.blocks.len() as u32;
            set_at(index, i, record);
            set_at(ends, i, record + 1);
            // The old grid fragment sits below the top captions, so its children's rectangles
            // start there rather than at the table's border box.
            let y = rect.y - origin.y - if parent == table { out.top } else { 0.0 };
            sorted.blocks.push(BlockRecord {
                node,
                parent,
                end: record + 1,
                flags: if anonymous { RECORD_ANONYMOUS } else { 0 },
                x: rect.x - origin.x,
                y,
                width: rect.width,
                height: rect.height,
                first_baseline: NO_BASELINE,
                last_baseline: NO_BASELINE,
                margin_top: 0.0,
                margin_bottom: 0.0,
                reach_top: 0.0,
                reach_bottom: rect.height,
                key: [0; 2],
            });
            continue;
        }
        let Some(live) = live.get(i).and_then(|live| live.as_ref()) else {
            continue;
        };
        let base = start.block + sorted.blocks.len() as u32;
        let paragraph = start.paragraph + sorted.paragraphs.len() as u32;
        let at = sorted.blocks.len();
        if sweep
            .records
            .copy(
                live,
                base,
                paragraph,
                start.atomics as u32,
                start.exclusions as u32,
                &mut sorted,
            )
            .is_none()
        {
            break;
        }
        set_at(index, i, base);
        set_at(ends, i, base + (live.end.block - live.start.block));
        if kind == Kind::Cell && parts.collapsed.is_some() {
            if let Some(plan) = laid.get(i) {
                let b = plan.border;
                scratch.borders.push((
                    base,
                    PhysicalEdges {
                        top: b[0],
                        right: b[1],
                        bottom: b[2],
                        left: b[3],
                    },
                ));
            }
        }
        let (parent, origin) = if kind == Kind::Cell {
            let cell = copy_at(&parts.cell_of, i, usize::MAX);
            let row_item = parts
                .cells
                .get(cell)
                .and_then(|c| parts.rows.get(c.row))
                .map_or(usize::MAX, |row| row.item);
            set_at(rows_of, i, row_item);
            match index.get(row_item).copied() {
                Some(parent) if parent != u32::MAX => {
                    (parent, rects.get(row_item).copied().unwrap_or_default())
                }
                _ => (table, PhysicalRect::default()),
            }
        } else {
            (table, PhysicalRect::default())
        };
        let shift_y = copy_at(&scratch.shifts, i, 0.0);
        let range = (live.end.block - live.start.block) as usize;
        if let Some(root) = sorted.blocks.get_mut(at) {
            root.parent = parent;
            root.x = rect.x - origin.x;
            root.y = rect.y - origin.y;
            root.width = rect.width;
            root.height = rect.height;
            root.reach_bottom = root.reach_bottom.max(rect.height);
        }
        if shift_y != 0.0 {
            // Only the direct children of the cell move: their y is relative to the cell.
            let end = (at + range).min(sorted.blocks.len());
            if let Some(children) = sorted.blocks.get_mut(at + 1..end) {
                for block in children {
                    if block.parent == base && block.flags & RECORD_POSITIONED == 0 {
                        block.y += shift_y;
                    }
                }
            }
            for text in sorted.paragraphs.iter_mut() {
                if text.block == base {
                    text.y += shift_y;
                }
            }
        }
        if kind == Kind::Cell {
            let row_item = copy_at(rows_of, i, usize::MAX);
            let cell_end = copy_at(ends, i, 0);
            if cell_end > copy_at(ends, row_item, 0) {
                set_at(ends, row_item, cell_end);
            }
        }
    }
    for row in &parts.rows {
        if let Some(group) = row.group {
            let end = copy_at(ends, row.item, 0).max(copy_at(ends, group, 0));
            if end > copy_at(ends, group, 0) {
                set_at(ends, group, end);
            }
        }
    }
    for (i, kind) in parts.kinds.iter().enumerate() {
        if matches!(kind, Kind::Row | Kind::Group) {
            let Some(&index) = index.get(i) else {
                continue;
            };
            if index == u32::MAX {
                continue;
            }
            let at = (index - start.block) as usize;
            if let Some(record) = sorted.blocks.get_mut(at) {
                record.end = copy_at(ends, i, 0);
            }
        }
    }
    if out.top != 0.0 {
        sweep.records.captions.insert(table, out.top);
    }
    if let Some(collapsed) = parts.collapsed.as_ref() {
        let (border, _, _, _) = table_edges(items.style, Some(collapsed), 0.0);
        sweep.records.borders.insert(
            table,
            PhysicalEdges {
                top: border[0],
                right: border[1],
                bottom: border[2],
                left: border[3],
            },
        );
    }
    sweep.records.rollback(start);
    for block in sorted.blocks.drain(..) {
        sweep.records.blocks.push(block);
    }
    for text in sorted.paragraphs.drain(..) {
        sweep.records.paragraphs.push(text);
    }
    sweep
        .records
        .paragraph_overflows
        .append(&mut sorted.paragraph_overflows);
    sweep.records.atomics.append(&mut sorted.atomics);
    sweep
        .records
        .atomic_ranges
        .append(&mut sorted.atomic_ranges);
    sweep.records.exclusions.append(&mut sorted.exclusions);
    sweep
        .records
        .exclusion_ranges
        .append(&mut sorted.exclusion_ranges);
    sweep.records.positioned.append(&mut sorted.positioned);
    sweep.records.recount_positioned();
    for (id, border) in scratch.borders.drain(..) {
        sweep.records.borders.insert(id, border);
    }
    sweep.work.sorted = sorted;
}

/// How far the content of each cell moves inside it for `vertical-align`.
#[inline(never)]
fn cell_shifts(
    items: &Items<'_, '_, '_>,
    parts: &TableParts,
    laid: &[CellPlan],
    out: &TableOut,
    natural: &[f32],
    scratch: &mut Emit,
) {
    let count = parts.items.len();
    let shifts = &mut scratch.shifts;
    shifts.clear();
    shifts.resize(count, 0.0);
    let baseline_of = &mut scratch.baseline_of;
    baseline_of.clear();
    baseline_of.resize(count, 0.0);
    let row_baseline = &mut scratch.row_baseline;
    row_baseline.clear();
    for cell in &parts.cells {
        let Some(live) = items.live.get(cell.item).and_then(|live| live.as_ref()) else {
            continue;
        };
        let records = &items.sweep.records;
        let Some(root) = records.blocks.get(live.start.block) else {
            continue;
        };
        let Some(plan) = laid.get(cell.item) else {
            continue;
        };
        let (p, b) = (plan.padding, plan.border);
        let pb = p[0] + p[2] + b[0] + b[2];
        // The height of the cell as it was probed without a block size.
        let probe = copy_at(natural, cell.item, 0.0);
        let probe = if probe > 0.0 { probe } else { root.height };
        // `in_flow_content_height`: the bottom of the last in-flow child or line of the cell.
        let top = b[0] + p[0];
        let mut bottom = top;
        for index in live.start.block + 1..live.end.block {
            if let Some(block) = records.blocks.get(index) {
                if block.parent == live.start.block {
                    bottom = bottom.max(block.y + block.height + block.margin_bottom);
                }
            }
        }
        for index in live.start.paragraph..live.end.paragraph {
            if let Some(text) = records.paragraphs.get(index) {
                if text.block == live.start.block {
                    bottom = bottom.max(text.y + text.height);
                }
            }
        }
        let in_flow = (bottom - top).max(0.0);
        let style = items
            .children
            .get(cell.item)
            .map_or(items.style, |child| child.style);
        let used = if style.height.is_auto() {
            in_flow.max(probe - pb)
        } else {
            in_flow
        };
        let baseline = if root.first_baseline.is_nan() {
            (probe - (b[2] + p[2])).max(b[0] + p[0])
        } else {
            root.first_baseline
        };
        set_at(baseline_of, cell.item, baseline);
        let h = out.rects.get(cell.item).map_or(0.0, |r| r.height);
        let content_h = (h - pb).max(0.0);
        let shift = match style.vertical_align {
            VerticalAlign::Middle => (content_h - used).max(0.0) / 2.0,
            VerticalAlign::Bottom => (content_h - used).max(0.0),
            VerticalAlign::Top => 0.0,
            _ => f32::NAN,
        };
        set_at(shifts, cell.item, shift);
        if shift.is_nan() {
            if row_baseline.len() <= cell.row {
                row_baseline.resize(cell.row + 1, 0.0);
            }
            let current = copy_at(row_baseline, cell.row, 0.0);
            set_at(row_baseline, cell.row, current.max(baseline));
        }
    }
    for cell in &parts.cells {
        let Some(&shift) = shifts.get(cell.item) else {
            continue;
        };
        if shift.is_nan() {
            let shift = copy_at(row_baseline, cell.row, 0.0) - copy_at(baseline_of, cell.item, 0.0);
            set_at(shifts, cell.item, shift);
        }
    }
}
