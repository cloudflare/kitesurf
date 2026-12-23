// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box metadata and live questions shared by the container adapters and probes.

use super::{Answer, ItemSize, Items, Sweep};
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::flex::helpers::is_oof;
use crate::fc::LayoutCtx;
use crate::geometry::WritingMode;
use crate::style_extract::BoxStyle;
use crate::sweep::intrinsic;
use crate::sweep::island::Island;
use crate::sweep::record::{NO_BASELINE, RECORD_ANONYMOUS};
use crate::BoxId;

#[derive(Clone, Copy)]
pub(in crate::sweep) struct Child<'a> {
    pub id: BoxId,
    pub node: &'a BoxNode,
    pub style: &'a BoxStyle,
    pub(super) order: usize,
}

pub(in crate::sweep) fn children<'a>(
    boxes: &'a BoxTree,
    parent: BoxId,
    out: &mut Vec<Child<'a>>,
) -> Option<usize> {
    out.clear();
    for (order, id) in boxes.children(parent).enumerate() {
        let node = boxes.get(id)?;
        out.push(Child {
            id,
            node,
            style: boxes.style_by_id(node.style_id),
            order,
        });
    }
    out.sort_by_key(|c| {
        if is_oof(c.style) {
            (true, 0)
        } else {
            (false, c.style.order)
        }
    });
    Some(out.partition_point(|c| !is_oof(c.style)))
}

impl Items<'_, '_, '_> {
    pub(super) fn widths(&mut self, i: usize, space: &ConstraintSpace) -> Option<(f32, f32)> {
        let child = self.children[i];
        let sweep = &mut self.sweep;
        sweep.records.stats.intrinsic += 1;
        if let (BoxKind::Block, Some(node)) = (child.node.kind, child.node.node_id) {
            if let Ok(size) = intrinsic::widths(
                sweep.doc,
                sweep.styles,
                sweep.finder,
                &mut sweep.work.widths,
                node,
                space,
            ) {
                return Some((size.min_content, size.max_content));
            }
        }
        sweep.records.stats.live_intrinsic += 1;
        None
    }
}

impl Sweep<'_, '_> {
    pub(super) fn leaf(
        &mut self,
        child: Child<'_>,
        parent: u32,
        space: &ConstraintSpace,
    ) -> Answer {
        self.records.stats.live += 1;
        let answer = probe(&mut self.context(), child, space);
        let island = Island {
            first_baseline: answer.size.first.unwrap_or(NO_BASELINE),
            last_baseline: answer.size.last.unwrap_or(NO_BASELINE),
            ..Island::default()
        };
        if let Some(root) = self.records.blocks.get(parent) {
            let node = child.node.node_id.unwrap_or(root.node);
            let id = self.push_island_at(parent, node, &island);
            if let Some(leaf) = self.records.blocks.get_mut(id) {
                leaf.width = answer.inline;
                if child.node.node_id.is_none() {
                    leaf.flags |= RECORD_ANONYMOUS;
                }
            }
        }
        answer
    }

    pub(super) fn context(&mut self) -> LayoutCtx<'_> {
        LayoutCtx::new(
            Some(self.doc),
            self.islands.layout.boxes,
            self.finder.text,
            &mut self.work.fragments,
            &mut self.work.cache,
        )
    }
}

pub(super) fn probe(ctx: &mut LayoutCtx<'_>, child: Child<'_>, space: &ConstraintSpace) -> Answer {
    let m = ctx.probe(child.id, space);
    let mode = WritingMode::HorizontalTb;
    Answer {
        inline: m.inline_size(mode),
        size: ItemSize {
            block: m.block_size(mode),
            first: m.block_baseline(mode, false),
            last: m.block_baseline(mode, true),
        },
        reads_height: true,
    }
}
