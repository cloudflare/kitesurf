// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::sweep::width_store::{self, WidthStore};
use super::{Adapter, Child, Items};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::flex::helpers::{is_oof, is_table, notices_height, set_item_block_basis};
use crate::fc::flex::Cfg;
use crate::fc::replaced_oof::fills_available;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::style_extract::{BoxStyle, FlexDirection, FlexWrap, LengthPctAuto};
use crate::sweep::flex::{Container, Intrinsic, ItemInfo, ItemSize, ItemSizes, Scratch, Space};

impl Child<'_> {
    fn info(&self, boxes: &BoxTree) -> ItemInfo {
        let meta = boxes.meta_of(self.node);
        let replaced = self.node.kind == BoxKind::Replaced;
        ItemInfo::new(
            meta.aspect_ratio,
            replaced && fills_available(self.style, meta),
            is_table(self.node.kind),
            replaced,
        )
    }
}

pub(in crate::sweep) struct Answers<'a, 'b> {
    pub ctx: &'a mut LayoutCtx<'b>,
    pub store: &'a mut WidthStore,
    pub children: &'a [Child<'a>],
    pub cfg: &'a Cfg<'a>,
}

impl Answers<'_, '_> {
    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> ItemSize {
        let space = self.item_space(item, inline, block);
        super::probe(self.ctx, self.children[item], &space).size
    }

    fn notices_height(&mut self, item: usize, given: bool) -> bool {
        notices_height(self.ctx, self.cfg, self.children[item].id, given)
    }
}

/// Fill `space` with the child space of one item. `space` starts as a clone of `cfg.space`,
/// and every field these rules touch is reset, so it can be reused for the next item.
fn write_item_space(
    space: &mut ConstraintSpace,
    cfg: &Cfg<'_>,
    child: &Child<'_>,
    inline: f32,
    block: Option<f32>,
) {
    let style = cfg.style;
    let known = block.is_some();
    let inline = inline.max(0.0);
    let block = block.unwrap_or(0.0).max(0.0);
    space.writing_mode = style.writing_mode;
    space.direction = style.direction;
    space.available = LogicalSize { inline, block };
    space.pct_inline = Some(cfg.content_inline.max(0.0));
    space.pct_block = known.then_some(block);
    space.fixed_inline = Some(inline);
    space.fixed_block = known.then_some(block);
    space.used_inline = Some(inline);
    space.used_block = known.then_some(block);
    space.is_new_bfc = true;
    space.definite_block = false;
    space.stretch_collapses = (false, false);
    space.quirk_pct_block = false;
    space.orthogonal = false;
    space.ignore_preferred_inline = false;
    space.set_annotation_space(0.0);
    space.set_trim_start(false);
    space.set_trim_end(false);
    space.set_subgrid_cols(None);
    space.set_subgrid_rows(None);
    space.set_subgrid_gaps(None);
    space.set_content_sized(cfg.space.content_sized);
    space.set_grown_box(cfg.space.grown_box);
    let s = child.style;
    let kind = child.node.kind;
    if is_oof(s) {
        space.available.block = 0.0;
        space.pct_block = None;
        space.fixed_block = None;
        space.used_block = None;
        return;
    }
    let table = is_table(kind);
    let pct_table = table
        && (matches!(s.width, LengthPctAuto::Percent(_))
            || matches!(s.height, LengthPctAuto::Percent(_))
            || matches!(s.width, LengthPctAuto::Calc { pct, .. } if pct != 0.0)
            || matches!(s.height, LengthPctAuto::Calc { pct, .. } if pct != 0.0));
    if pct_table {
        space.pct_inline = None;
    }
    if cfg.is_row {
        if !known
            && (table || matches!(kind, BoxKind::Grid | BoxKind::Flex))
            && [s.height, s.min_height(), s.max_height()]
                .iter()
                .any(|v| v.has_percentage())
        {
            space.pct_block = cfg.content_block;
        }
        space.definite_block = known && s.height.is_auto();
    } else if !known {
        if !s.height.is_auto() || s.aspect_ratio().is_some() || table {
            space.set_content_sized(Some(child.id));
        }
    } else {
        let flex_basis = s.flex_basis();
        let has_basis = flex_basis.resolve(cfg.content_block).is_some()
            || s.height.resolve(cfg.content_block).is_some();
        let grown = cfg.content_block.is_none() && (!has_basis || flex_basis.has_percentage());
        space.set_grown_box(grown.then_some(child.id));
        space.definite_block = !grown;
    }
}

/// Fill `space` with the measure space of one item, resetting what measure asks can change.
fn write_measure_space(
    space: &mut ConstraintSpace,
    cfg: &Cfg<'_>,
    child: &Child<'_>,
    boxes: &BoxTree,
    stretch: Option<f32>,
    kind: Intrinsic,
) {
    let inline = cfg.content_inline.max(0.0);
    space.pct_inline = Some(inline);
    space.fixed_inline = Some(inline);
    space.available.inline = inline;
    space.orthogonal = false;
    space.ignore_preferred_inline = false;
    space.set_trim_start(false);
    space.set_trim_end(false);
    space.pct_block = cfg.space.pct_block;
    space.fixed_block = cfg.space.fixed_block;
    space.available.block = cfg.space.available.block;
    space.definite_block = cfg.space.definite_block;
    let s = child.style;
    if is_oof(s) {
        return;
    }
    if is_table(child.node.kind) && kind != Intrinsic::TableFloor {
        space.pct_inline = None;
        space.fixed_inline = None;
    }
    if let Some(height) = stretch {
        space.pct_block = stretch;
        space.fixed_block = stretch;
        space.available.block = height;
    }
    if cfg.is_row && kind != Intrinsic::TableFloor {
        set_item_block_basis(space, child.node.kind, s, cfg.content_block, stretch);
        space.ignore_preferred_inline = kind == Intrinsic::Content;
        if space.ignore_preferred_inline
            && child.node.kind == BoxKind::Replaced
            && s.width.has_percentage()
            && boxes.meta_of(child.node).is_form_control
        {
            space.pct_inline = None;
            space.fixed_inline = None;
        }
    }
}

/// A column item measured at its preferred width: the rare case that measures it again.
#[cold]
#[inline(never)]
fn measure_calc(
    store: &mut WidthStore,
    ctx: &mut LayoutCtx<'_>,
    child: Child<'_>,
    space: &ConstraintSpace,
) -> (f32, f32) {
    let mut changed = space.clone();
    changed.ignore_preferred_inline = true;
    let sizes = width_store::old_measure(store, ctx, child.id, child.node.node_id, &changed, false);
    (sizes.min_content, sizes.max_content)
}

impl Answers<'_, '_> {
    fn measure(&mut self, item: usize, kind: Intrinsic, space: &ConstraintSpace) -> (f32, f32) {
        let child = self.children[item];
        let preferred = !self.cfg.is_row && kind == Intrinsic::Preferred && !is_oof(child.style);
        if preferred && matches!(child.style.width, LengthPctAuto::CalcSize { .. }) {
            return measure_calc(self.store, self.ctx, child, space);
        }
        let sizes = width_store::old_measure(
            self.store,
            self.ctx,
            child.id,
            child.node.node_id,
            space,
            false,
        );
        (sizes.min_content, sizes.max_content)
    }

    fn item_space(&self, item: usize, inline: f32, block: Option<f32>) -> ConstraintSpace {
        let mut space = self.cfg.space.clone();
        write_item_space(&mut space, self.cfg, &self.children[item], inline, block);
        space
    }
}

pub(in crate::sweep) fn config<'a>(
    container: &Container<'a>,
    space: &'a ConstraintSpace,
) -> Cfg<'a> {
    let style = container.style;
    let is_row = matches!(
        style.flex_direction(),
        FlexDirection::Row | FlexDirection::RowReverse
    );
    Cfg {
        style,
        space,
        is_row,
        main_reverse: container.main_reverse,
        cross_reverse: container.cross_reverse,
        content_inline: container.inline,
        content_block: container.block,
        content_origin_block: container.origin.1,
        main_gap: if is_row {
            style.column_gap().resolve(container.inline)
        } else {
            style.row_gap().resolve(container.block.unwrap_or(0.0))
        },
        is_grown: false,
        max_block: f32::INFINITY,
        column_trials: false,
    }
}

struct Flex<'s, 'i, 'a, 'r, 'c> {
    items: &'s mut Items<'i, 'a, 'r>,
    cfg: &'s Cfg<'c>,
    space: &'s mut Option<Space>,
    measure: Option<ConstraintSpace>,
}

impl Flex<'_, '_, '_, '_, '_> {
    fn ask<T>(&mut self, f: impl FnOnce(&mut Answers<'_, '_>) -> T) -> T {
        let (mut ctx, store) = self.items.sweep.context_and_store();
        f(&mut Answers {
            ctx: &mut ctx,
            store,
            children: self.items.children,
            cfg: self.cfg,
        })
    }
}

/// The last item's space, rewritten in place only when the item or its sizes differ.
fn cached_space<'s>(
    slot: &'s mut Option<Space>,
    children: &[Child<'_>],
    cfg: &Cfg<'_>,
    item: usize,
    inline: f32,
    block: Option<f32>,
) -> &'s ConstraintSpace {
    let fresh = slot.is_none();
    let slot = slot.get_or_insert_with(|| Space {
        item: usize::MAX,
        inline: f32::NAN,
        block: None,
        space: cfg.space.clone(),
    });
    if slot.item != item || slot.inline != inline || slot.block != block {
        let child = children.get(item);
        if !fresh && (slot.item == usize::MAX || child.is_none()) {
            slot.space = cfg.space.clone();
        }
        if let Some(child) = child {
            write_item_space(&mut slot.space, cfg, child, inline, block);
        }
        slot.item = item;
        slot.inline = inline;
        slot.block = block;
    }
    &slot.space
}

fn place_item(
    items: &mut Items<'_, '_, '_>,
    cfg: &Cfg<'_>,
    slot: &mut Option<Space>,
    item: usize,
    inline: f32,
    block: Option<f32>,
    rect: PhysicalRect,
    margins: Option<PhysicalEdges>,
) -> Option<bool> {
    let space = cached_space(slot, items.children, cfg, item, inline, block);
    items.place(item, inline, block, space, rect, margins)
}

impl ItemSizes for Flex<'_, '_, '_, '_, '_> {
    fn style(&self, item: usize) -> &BoxStyle {
        self.items.children[item].style
    }

    fn info(&self, item: usize) -> ItemInfo {
        self.items.children[item].info(self.items.sweep.islands.layout.boxes)
    }

    fn intrinsic(&mut self, item: usize, stretch: Option<f32>, kind: Intrinsic) -> (f32, f32) {
        let Self {
            items,
            cfg,
            measure,
            ..
        } = self;
        let (items, cfg, measure) = (&mut **items, &**cfg, measure);
        let measure = measure.get_or_insert_with(|| cfg.space.clone());
        let child = items.children[item];
        write_measure_space(
            measure,
            cfg,
            &child,
            items.sweep.islands.layout.boxes,
            stretch,
            kind,
        );
        let calc = !cfg.is_row
            && kind == Intrinsic::Preferred
            && !is_oof(child.style)
            && matches!(child.style.width, LengthPctAuto::CalcSize { .. });
        if !calc
            && matches!(
                child.node.kind,
                BoxKind::Flex | BoxKind::Grid | BoxKind::Table | BoxKind::AnonymousTableWrapper
            )
        {
            if let Some(node) = child.node.node_id {
                let sizes = items.sweep.intrinsic_widths(node, measure);
                return (sizes.min_content, sizes.max_content);
            }
        }
        if let Some(size) = items.widths(item, measure) {
            return size;
        }
        let (mut ctx, store) = items.sweep.context_and_store();
        let mut answers = Answers {
            ctx: &mut ctx,
            store,
            children: items.children,
            cfg,
        };
        answers.measure(item, kind, measure)
    }

    fn notices_height(&mut self, item: usize, given: bool) -> bool {
        let space = self.items.space;
        let id = self.items.children[item].id;
        if given {
            self.items.sweep.reads(id, space).own
        } else {
            self.ask(|a| a.notices_height(item, given))
        }
    }

    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> ItemSize {
        self.items.sweep.records.stats.at += 1;
        if is_oof(self.style(item)) {
            self.items.sweep.records.stats.live += 1;
            let Some(child) = self.items.children.get(item) else {
                return ItemSize::default();
            };
            let id = child.id;
            let sweep = &mut *self.items.sweep;
            sweep.tally_old("item", id, || "outOfFlow".to_string());
            return self.ask(|a| a.at(item, inline, block));
        }
        let Self {
            items, cfg, space, ..
        } = self;
        let (items, cfg, space) = (&mut **items, &**cfg, &mut **space);
        let space = cached_space(space, items.children, cfg, item, inline, block);
        items.answer(item, inline, block, space, false).size
    }
}

impl Scratch {
    #[inline(never)]
    fn place_flex(
        &mut self,
        items: &mut Items<'_, '_, '_>,
        container: &Container<'_>,
        cfg: &Cfg<'_>,
        space: &mut Option<Space>,
        count: usize,
    ) -> Option<ItemSize> {
        let mut flex = Flex {
            items,
            cfg,
            space,
            measure: None,
        };
        let size = container.layout(count, &mut flex, self).ok()?;
        let rects = &self.rects;
        let Flex {
            items, cfg, space, ..
        } = flex;
        let items_of = &self.items;
        let stretches = &self.stretches;
        let measured = &self.measured;
        let placed = rects
            .iter()
            .zip(items_of.iter())
            .zip(stretches.iter())
            .zip(measured.iter())
            .enumerate();
        for (i, (((&rect, item), &stretches), &measured)) in placed {
            let (inline, block) = self.constraint(container, item, stretches, measured);
            let margins = self.margins.get(i).copied();
            if !place_item(items, cfg, space, i, inline, block, rect, margins)? {
                break;
            }
        }
        Some(size)
    }
}

impl Adapter for Scratch {
    fn layout(&mut self, items: &mut Items<'_, '_, '_>) -> Option<ItemSize> {
        let style = items.style;
        let used = items.used;
        let origin = if style.direction == Direction::Ltr {
            used.edge_left
        } else {
            style.border[1] + style.padding()[1].resolve(items.space.pct_inline.unwrap_or(0.0))
        };
        let container = Container {
            style,
            inline: used.width,
            block: used.height,
            resolved_limits: Some((used.min_height, used.max_height)),
            pct_block: items.space.pct_block,
            origin: (origin, used.edge_top),
            edges: used.edges_y,
            physical: PhysicalSize {
                width: used.width + used.edges_x,
                height: used.height.unwrap_or(0.0) + used.edges_y,
            },
            main_reverse: matches!(
                style.flex_direction(),
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            ),
            cross_reverse: style.flex_wrap() == FlexWrap::WrapReverse,
        };
        let count = items.children.len();
        let space = items.space;
        let cfg = config(&container, space);
        let mut slot = self.space.take();
        if let Some(slot) = slot.as_mut() {
            slot.item = usize::MAX;
        }
        let result = self.place_flex(items, &container, &cfg, &mut slot, count);
        self.space = slot;
        result
    }

    fn positioned(&self, items: &mut Items<'_, '_, '_>) {
        items.positioned(self.positioned.iter().copied());
    }
}
