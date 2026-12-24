// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sizes of grid items with an aspect ratio (CSS Grid §6.2, CSS Sizing 4 §5.1).

use super::{axis_max, axis_min, clamp, content_size, fit_content_inline, Axis, Item};
use crate::fc::block::{ratio_block_from_inline, ratio_border_box, ratio_inline_from_block};
use crate::geometry::{LogicalEdges, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, LengthPctAuto};

/// Whether an item asks to be stretched. `normal` also stretches, but gives way to a ratio.
pub(super) fn stretches_explicitly(own: AlignValue, container: AlignValue) -> bool {
    own == AlignValue::Stretch || (own == AlignValue::Auto && container == AlignValue::Stretch)
}

/// The content sizes that decide the size of a grid item with an aspect ratio. Pairs hold the
/// inline and the block axis, or a minimum and a maximum.
pub(super) struct RatioItem {
    pub(super) inline: Option<f32>,
    pub(super) block: Option<f32>,
    pub(super) area: (f32, f32),
    /// Set on an axis that stretches, and true where the author asked for it.
    pub(super) stretch: (Option<bool>, Option<bool>),
    /// The fit-content inline size, and the least block size when the ratio decides it.
    pub(super) content: (f32, f32),
    pub(super) limits: (f32, f32),
    pub(super) block_limits: (f32, f32),
    pub(super) edges: (f32, f32),
    pub(super) border_box: bool,
    pub(super) vertical: bool,
    pub(super) ratio: f32,
}

impl RatioItem {
    /// A size or an explicit stretch decides its own axis and the ratio the other. Without
    /// either, the inline axis stretches if it can, then the block axis.
    pub(super) fn size(&self) -> (f32, f32) {
        let (ia, ba) = self.area;
        let explicit_b = self.stretch.1 == Some(true);
        let block = self.block.or_else(|| explicit_b.then_some(ba));
        if let Some(inline) = self.inline {
            return (inline, block.unwrap_or_else(|| self.block_for(inline)));
        }
        let limited = |inline: f32| clamp(inline, self.limits.0, self.limits.1);
        if self.stretch.0 == Some(true) {
            return (ia, block.unwrap_or_else(|| self.block_for(limited(ia))));
        }
        let (min, max) = self.block_limits;
        let transferred = |inline: f32| clamp(inline, self.inline_for(min), self.inline_for(max));
        if let Some(block) = block {
            return (transferred(self.inline_for(block)), block);
        }
        if self.stretch.0.is_none() && self.stretch.1.is_some() {
            let block = ba.max(self.content.1);
            return (transferred(self.inline_for(ba)), block);
        }
        let inline = self.stretch.0.map_or(self.content.0, |_| ia);
        let inline = limited(transferred(inline));
        (inline, self.block_for(inline))
    }

    /// The block size for `inline`, which the content of the item can make taller.
    fn block_for(&self, inline: f32) -> f32 {
        let (ii, ib) = self.edges;
        ratio_block_from_inline(self.ratio, inline, ii, ib, self.vertical, self.border_box)
            .max(self.content.1)
    }

    fn inline_for(&self, block: f32) -> f32 {
        let (ii, ib) = self.edges;
        ratio_inline_from_block(self.ratio, block, ii, ib, self.vertical, self.border_box)
    }
}

/// The inline axis of an item whose row has no size yet.
pub(super) struct RowlessInline {
    pub(super) area: f32,
    pub(super) available: f32,
    pub(super) margins: [f32; 2],
    pub(super) size: Option<f32>,
    pub(super) stretch: Option<bool>,
}

/// The content inline size of an item with an aspect ratio while its row has no size yet.
pub(super) fn rowless_inline_size(
    item: &Item,
    style: &BoxStyle,
    mode: WritingMode,
    pb: LogicalEdges,
    axis: RowlessInline,
) -> f32 {
    let inset_i = pb.inline_start + pb.inline_end;
    let inset_b = pb.block_start + pb.block_end;
    let limit = |value: LengthPctAuto, basis: Option<f32>, inset: f32| {
        let value = value.resolve(basis)?;
        Some(content_size(style, value.max(0.0), inset))
    };
    let columns = |value: LengthPctAuto| limit(value, Some(axis.area), inset_i);
    let rows = |value: LengthPctAuto| limit(value, None, inset_b);
    let limits = (
        columns(axis_min(style, mode, Axis::Columns)).unwrap_or(0.0),
        columns(axis_max(style, mode, Axis::Columns)).unwrap_or(f32::INFINITY),
    );
    let input = RatioItem {
        inline: axis.size.map(|inline| clamp(inline, limits.0, limits.1)),
        block: None,
        area: (axis.available, 0.0),
        stretch: (axis.stretch, None),
        content: (
            fit_content_inline(item, inset_i, axis.margins, axis.available),
            0.0,
        ),
        limits,
        block_limits: (
            rows(axis_min(style, mode, Axis::Rows)).unwrap_or(0.0),
            rows(axis_max(style, mode, Axis::Rows)).unwrap_or(f32::INFINITY),
        ),
        edges: (inset_i, inset_b),
        border_box: ratio_border_box(style),
        vertical: mode.is_vertical(),
        ratio: style.aspect_ratio().unwrap_or(1.0),
    };
    input.size().0
}
