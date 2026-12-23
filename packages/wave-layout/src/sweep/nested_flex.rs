// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::sweep::width_store::{self, WidthStore};
use super::{Adapter, Child, Items};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::flex::helpers::{
    child_space, is_oof, is_table, item_child_space, measure_space_cfg, notices_height,
    set_item_block_basis,
};
use crate::fc::flex::Cfg;
use crate::fc::replaced_oof::fills_available;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::style_extract::{BoxStyle, FlexDirection, FlexWrap, LengthPctAuto};
use crate::sweep::flex::{Container, Intrinsic, ItemInfo, ItemSize, ItemSizes, Scratch, Space};

impl Child<'_> {
    fn info(&self, boxes: &BoxTree) -> ItemInfo {
        let meta = boxes.meta_of(self.node);
        let replaced = self.node.kind == BoxKind::Replaced;
        ItemInfo {
            ratio: meta.aspect_ratio,
            fills_available: replaced && fills_available(self.style, meta),
            table: is_table(self.node.kind),
            replaced,
        }
    }
}

pub(in crate::sweep) struct Answers<'a, 'b> {
    pub ctx: &'a mut LayoutCtx<'b>,
    pub store: &'a mut WidthStore,
    pub children: &'a [Child<'a>],
    pub cfg: &'a Cfg<'a>,
    pub intrinsic: usize,
    pub at: usize,
}

impl ItemSizes for Answers<'_, '_> {
    fn style(&self, item: usize) -> &BoxStyle {
        self.children[item].style
    }

    fn info(&self, item: usize) -> ItemInfo {
        self.children[item].info(self.ctx.boxes)
    }

    fn intrinsic(&mut self, item: usize, stretch: Option<f32>, kind: Intrinsic) -> (f32, f32) {
        self.intrinsic += 1;
        let space = self.measure_space(item, stretch, kind);
        self.measure(item, kind, &space)
    }

    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> ItemSize {
        self.at += 1;
        let space = self.item_space(item, inline, block);
        super::probe(self.ctx, self.children[item], &space).size
    }

    fn notices_height(&mut self, item: usize, given: bool) -> bool {
        notices_height(self.ctx, self.cfg, self.children[item].id, given)
    }
}

impl Answers<'_, '_> {
    fn measure_space(&self, item: usize, stretch: Option<f32>, kind: Intrinsic) -> ConstraintSpace {
        let child = &self.children[item];
        let mut space = measure_space_cfg(self.cfg);
        if is_oof(child.style) {
            return space;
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
        if self.cfg.is_row && kind != Intrinsic::TableFloor {
            set_item_block_basis(
                &mut space,
                child.node.kind,
                child.style,
                self.cfg.content_block,
                stretch,
            );
            space.ignore_preferred_inline = kind == Intrinsic::Content;
            if space.ignore_preferred_inline
                && child.node.kind == BoxKind::Replaced
                && child.style.width.has_percentage()
                && self.ctx.boxes.meta_of(child.node).is_form_control
            {
                space.pct_inline = None;
                space.fixed_inline = None;
            }
        }
        space
    }

    fn measure(&mut self, item: usize, kind: Intrinsic, space: &ConstraintSpace) -> (f32, f32) {
        let child = self.children[item];
        let preferred = !self.cfg.is_row && kind == Intrinsic::Preferred && !is_oof(child.style);
        let changed = (preferred && matches!(child.style.width, LengthPctAuto::CalcSize { .. }))
            .then(|| {
                let mut space = space.clone();
                space.ignore_preferred_inline = true;
                space
            });
        let space = changed.as_ref().unwrap_or(space);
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
        let child = &self.children[item];
        let mut space = item_child_space(
            self.ctx,
            self.cfg,
            child.id,
            inline,
            block.unwrap_or(0.0),
            block.is_some(),
        );
        if is_oof(child.style) {
            space = child_space(self.cfg, inline, 0.0, false);
        } else if self.cfg.is_row {
            if block.is_none()
                && (is_table(child.node.kind)
                    || matches!(child.node.kind, BoxKind::Grid | BoxKind::Flex))
                && [
                    child.style.height,
                    child.style.min_height,
                    child.style.max_height,
                ]
                .iter()
                .any(|v| v.has_percentage())
            {
                space.pct_block = self.cfg.content_block;
            }
            space.definite_block = block.is_some() && child.style.height.is_auto();
        } else if block.is_none() {
            if !child.style.height.is_auto()
                || child.style.aspect_ratio.is_some()
                || is_table(child.node.kind)
            {
                space.content_sized = Some(child.id);
            }
        } else {
            let has_basis = child
                .style
                .flex_basis
                .resolve(self.cfg.content_block)
                .is_some()
                || child.style.height.resolve(self.cfg.content_block).is_some();
            let grown = self.cfg.content_block.is_none()
                && (!has_basis || child.style.flex_basis.has_percentage());
            space.grown_box = grown.then_some(child.id);
            space.definite_block = !grown;
        }
        space
    }
}

pub(in crate::sweep) fn config<'a>(
    container: &Container<'a>,
    space: &'a ConstraintSpace,
) -> Cfg<'a> {
    let style = container.style;
    let is_row = matches!(
        style.flex_direction,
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
            style.column_gap.resolve(container.inline)
        } else {
            style.row_gap.resolve(container.block.unwrap_or(0.0))
        },
        is_grown: false,
        max_block: f32::INFINITY,
    }
}

struct Flex<'s, 'i, 'a, 'r, 'c> {
    items: &'s mut Items<'i, 'a, 'r>,
    cfg: &'s Cfg<'c>,
    spaces: &'s mut Vec<Space>,
}

impl Flex<'_, '_, '_, '_, '_> {
    fn ask<T>(&mut self, f: impl FnOnce(&mut Answers<'_, '_>) -> T) -> T {
        let (mut ctx, store) = self.items.sweep.context_and_store();
        f(&mut Answers {
            ctx: &mut ctx,
            store,
            children: self.items.children,
            cfg: self.cfg,
            intrinsic: 0,
            at: 0,
        })
    }

    fn place(
        &mut self,
        i: usize,
        inline: f32,
        block: Option<f32>,
        rect: PhysicalRect,
        margins: Option<PhysicalEdges>,
    ) -> Option<bool> {
        let space = cached_space(self.items, self.cfg, self.spaces, i, inline, block);
        self.items.place(i, inline, block, space, rect, margins)
    }
}

/// The item's space for `(inline, block)`, rebuilt only when it differs from the last ask.
fn cached_space<'s>(
    items: &mut Items<'_, '_, '_>,
    cfg: &Cfg<'_>,
    spaces: &'s mut Vec<Space>,
    item: usize,
    inline: f32,
    block: Option<f32>,
) -> &'s ConstraintSpace {
    if spaces.len() <= item {
        spaces.resize_with(item + 1, || Space {
            inline: f32::NAN,
            block: None,
            space: cfg.space.clone(),
        });
    }
    let slot = &mut spaces[item];
    if slot.inline != inline || slot.block != block {
        let (mut ctx, store) = items.sweep.context_and_store();
        let mut answers = Answers {
            ctx: &mut ctx,
            store,
            children: items.children,
            cfg,
            intrinsic: 0,
            at: 0,
        };
        slot.space = answers.item_space(item, inline, block);
        slot.inline = inline;
        slot.block = block;
    }
    &spaces[item].space
}

impl ItemSizes for Flex<'_, '_, '_, '_, '_> {
    fn style(&self, item: usize) -> &BoxStyle {
        self.items.children[item].style
    }

    fn info(&self, item: usize) -> ItemInfo {
        self.items.children[item].info(self.items.sweep.islands.layout.boxes)
    }

    fn intrinsic(&mut self, item: usize, stretch: Option<f32>, kind: Intrinsic) -> (f32, f32) {
        let space = self.ask(|a| a.measure_space(item, stretch, kind));
        self.items
            .widths(item, &space)
            .unwrap_or_else(|| self.ask(|a| a.measure(item, kind, &space)))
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
            let id = self.items.children[item].id;
            let sweep = &mut *self.items.sweep;
            sweep.tally_old("item", id, || "outOfFlow".to_string());
            return self.ask(|a| a.at(item, inline, block));
        }
        let space = cached_space(self.items, self.cfg, self.spaces, item, inline, block);
        self.items.answer(item, inline, block, space, false).size
    }
}

impl Adapter for Scratch {
    fn layout(&mut self, items: &mut Items<'_, '_, '_>) -> Option<ItemSize> {
        let style = items.style;
        let used = items.used;
        let origin = if style.direction == Direction::Ltr {
            used.edge_left
        } else {
            style.border[1] + style.padding[1].resolve(items.space.pct_inline.unwrap_or(0.0))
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
                style.flex_direction,
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            ),
            cross_reverse: style.flex_wrap == FlexWrap::WrapReverse,
        };
        let count = items.children.len();
        let space = items.space;
        let cfg = config(&container, space);
        let mut spaces = std::mem::take(&mut self.spaces);
        for slot in &mut spaces {
            slot.inline = f32::NAN;
        }
        let result = (|| {
            let mut flex = Flex {
                items,
                cfg: &cfg,
                spaces: &mut spaces,
            };
            let size = container.layout(count, &mut flex, self).ok()?;
            for (i, &rect) in self.rects.iter().enumerate() {
                let (inline, block) = self.constraint(&container, i);
                let margins = self.margins.get(i).copied();
                if !flex.place(i, inline, block, rect, margins)? {
                    break;
                }
            }
            Some(size)
        })();
        self.spaces = spaces;
        result
    }

    fn positioned(&self, items: &mut Items<'_, '_, '_>) {
        items.positioned(self.positioned.iter().copied());
    }
}
