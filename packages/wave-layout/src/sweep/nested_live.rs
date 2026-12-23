// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box metadata and live questions shared by the container adapters and probes.

use super::{Answer, ItemSize, Sweep};
use crate::box_tree::{BoxNode, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::flex::helpers::is_oof;
use crate::fc::LayoutCtx;
use crate::geometry::WritingMode;
use crate::style_extract::BoxStyle;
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

impl Sweep<'_, '_> {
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
