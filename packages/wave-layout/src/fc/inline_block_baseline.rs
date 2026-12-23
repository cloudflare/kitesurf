// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Baseline of an inline-block whose last baseline comes from a table or a scroll container.
//! Tables give none, and a scroll container gives the bottom of its margin box. Flex and grid
//! alignment use the ordinary baselines instead, so this one is looked up when it is needed.

use crate::box_tree::BoxKind;
use crate::fc::LayoutCtx;
use crate::style_extract::{BoxStyle, FloatSide, OverflowMode, PositionKind};
use crate::{BoxId, FragmentId};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BaselineSource {
    /// The fragment's own last baseline, if it has one.
    Own,
    /// An inline-block around it has to look at the children.
    Children,
}

pub(super) fn is_table(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    let kind = ctx.boxes.get(id).map(|node| node.kind);
    matches!(kind, Some(BoxKind::Table | BoxKind::AnonymousTableWrapper))
}

pub(super) fn hides_baselines(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    ctx.boxes
        .style(id)
        .is_some_and(|style| style.hides_baselines() || style.skips_contents())
}

fn scrolls(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    let hides = |mode| !matches!(mode, OverflowMode::Visible | OverflowMode::Clip);
    let scrolls = |style: &BoxStyle| hides(style.overflow_x) || hides(style.overflow_y);
    ctx.boxes.style(id).is_some_and(scrolls)
}

pub(super) fn baseline_source(ctx: &LayoutCtx<'_>, id: FragmentId) -> BaselineSource {
    let Some(fragment) = ctx.fragments.get(id) else {
        return BaselineSource::Own;
    };
    let children = fragment.baseline_in_children()
        || is_table(ctx, fragment.box_id)
        || scrolls(ctx, fragment.box_id);
    if children {
        BaselineSource::Children
    } else {
        BaselineSource::Own
    }
}

/// Distance from the top of `fragment` to its baseline as an inline-block.
pub(super) fn inline_block_baseline(ctx: &LayoutCtx<'_>, mut fragment: FragmentId) -> Option<f32> {
    let mut top = 0.0;
    loop {
        let mut found = None;
        for id in ctx.fragments.children(fragment) {
            let Some(child) = ctx.fragments.get(id) else {
                continue;
            };
            let in_flow = ctx.boxes.style(child.box_id).is_none_or(|style| {
                style.float == FloatSide::None
                    && !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            });
            if !in_flow || is_table(ctx, child.box_id) || hides_baselines(ctx, child.box_id) {
                continue;
            }
            let y = child.border_rect.y;
            if scrolls(ctx, child.box_id) {
                let margin = child.margin(ctx.fragments).bottom;
                found = Some((y + child.border_rect.height + margin, None));
            } else if child.baseline_in_children() {
                found = Some((y, Some(id)));
            } else if let Some(base) = child.last_baseline().or(child.first_baseline()) {
                found = Some((y + base, None));
            }
        }
        let (offset, next) = found?;
        top += offset;
        match next {
            Some(next) => fragment = next,
            None => return Some(top),
        }
    }
}
