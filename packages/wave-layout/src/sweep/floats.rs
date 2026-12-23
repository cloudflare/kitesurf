// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Floats, clearance and bands in one block formatting context, without boxes or fragments. The
//! arithmetic follows `fc/block.rs` and `fc/inline/floats.rs`, because the results have to be
//! equal to the last bit.

use crate::context::{ExclusionSpace, FloatBandSide, FloatExclusion};
use crate::fc::block::clear_flags;
use crate::geometry::{Direction, LogicalPoint, LogicalRect, LogicalSize};
use crate::style_extract::{BoxStyle, FloatSide};

/// The same slack as `fc/inline.rs` uses for a band that just fits.
pub(super) const FIT_SLACK: f32 = 1e-3;

/// The margin box of a float, and where its border box starts inside it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MarginBox {
    pub(super) inline: f32,
    pub(super) block: f32,
    pub(super) inline_start: f32,
    pub(super) block_start: f32,
}

/// The inline band of the block whose content is being laid out, in the coordinates of the
/// formatting context.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Band {
    pub(super) origin: f32,
    pub(super) inline: f32,
}

/// The floats of one block formatting context, and the band of the block being walked.
#[derive(Clone, Debug)]
pub(super) struct Floats {
    space: ExclusionSpace,
    band: Band,
    direction: Direction,
}

impl Floats {
    pub(super) fn new(band: Band, direction: Direction) -> Self {
        Self {
            space: ExclusionSpace::new(),
            band,
            direction,
        }
    }

    /// The band of the block whose children are about to be laid out.
    pub(super) fn set_band(&mut self, band: Band) {
        self.band = band;
    }

    pub(super) fn len(&self) -> usize {
        self.space.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.space.is_empty()
    }

    /// The free inline range at `y` for a box `height` high, in the block's own coordinates.
    pub(super) fn band(&self, y: f32, height: f32) -> (f32, f32) {
        if self.space.ends_above(y) {
            return (0.0, self.band.inline);
        }
        let within = (self.band.origin, self.band.origin + self.band.inline);
        let free = self.space.available_band(y, height, within);
        local_band(free, self.band.origin, self.band.inline)
    }

    /// The end of every float, for the height of the context that holds them.
    pub(super) fn end(&self) -> f32 {
        self.space.max_float_block_end()
    }

    /// Where a box with a context of its own fits beside the floats: its block position and its
    /// local inline band. `margins` may overlap floats, so each only counts where it reaches past
    /// them. This is `local_float_band` of `fc/block.rs`.
    pub(super) fn band_for_block(
        &self,
        start: f32,
        inline: f32,
        block: f32,
        margins: (f32, f32),
    ) -> (f32, f32, f32) {
        let within = (self.band.origin, self.band.origin + self.band.inline);
        let max_end = self.space.max_float_block_end();
        let needed = block.max(1.0);
        let mut at = start;
        loop {
            let (y, gs, ge) = self.space.find_band_for_box(at, inline, needed, within);
            let (local_start, local_end) = self.margin_band(gs, ge, margins);
            if local_end - local_start >= inline - FIT_SLACK
                || inline + margins.0 + margins.1 > self.band.inline
                || y >= max_end
            {
                return (y, local_start, local_end);
            }
            let width = (ge - gs).max(0.0);
            let (next_y, _, _) =
                self.space
                    .find_band_for_box(y + FIT_SLACK, width + FIT_SLACK, needed, within);
            if next_y <= y + FIT_SLACK {
                let (fallback, _, _) = self
                    .space
                    .find_band_for_box(max_end, inline, needed, within);
                let (fg_s, fg_e) = self.space.available_band(fallback, block, within);
                let (fs, fe) = self.margin_band(fg_s, fg_e, margins);
                return (fallback, fs, fe);
            }
            at = next_y;
        }
    }

    fn margin_band(&self, start: f32, end: f32, margins: (f32, f32)) -> (f32, f32) {
        let inline = self.band.inline;
        let start = (start - self.band.origin).clamp(0.0, inline);
        let end = (end - self.band.origin).min(inline);
        if start <= 0.0 && end >= inline {
            return (margins.0, (inline - margins.1).max(margins.0));
        }
        let start = start.max(margins.0);
        (start, end.min(inline - margins.1).max(start))
    }

    /// Place a float whose size is known and record its exclusion. Returns the border box origin
    /// relative to the content box of the block that holds it, as `layout_float` does.
    pub(super) fn place(
        &mut self,
        style: &BoxStyle,
        margin_box: MarginBox,
        cursor: f32,
        pending: f32,
    ) -> (f32, f32) {
        self.place_float(style, margin_box, cursor, pending)
    }

    fn place_float(
        &mut self,
        style: &BoxStyle,
        margin_box: MarginBox,
        cursor: f32,
        pending: f32,
    ) -> (f32, f32) {
        let (clear_start, clear_end) = clear_flags(style.clear, self.direction);
        let mut start = cursor + pending;
        if clear_start || clear_end {
            start = self.space.clearance_offset(clear_start, clear_end, start);
        }
        if !self.space.is_empty() {
            start = start.max(self.space.max_float_block_start());
        }
        let (band_y, local_start, local_end) =
            self.band_for_block(start, margin_box.inline, margin_box.block, (0.0, 0.0));
        let at_inline_end = (style.float == FloatSide::Right) == (self.direction == Direction::Ltr);
        let side = if at_inline_end {
            FloatBandSide::Right
        } else {
            FloatBandSide::Left
        };
        let inline = match side {
            FloatBandSide::Left => local_start,
            FloatBandSide::Right => (local_end - margin_box.inline).max(local_start),
        };
        let rect = LogicalRect {
            origin: LogicalPoint {
                inline: self.band.origin + inline,
                block: band_y,
            },
            size: LogicalSize {
                inline: margin_box.inline,
                block: margin_box.block,
            },
        };
        self.space.add_float(FloatExclusion { rect, side });
        (
            inline + margin_box.inline_start,
            band_y + margin_box.block_start,
        )
    }

    /// The block position after clearing the sides that `style.clear` names.
    pub(super) fn clearance(&self, style: &BoxStyle, y: f32) -> f32 {
        let (clear_start, clear_end) = clear_flags(style.clear, self.direction);
        if !clear_start && !clear_end {
            return y;
        }
        self.space.clearance_offset(clear_start, clear_end, y)
    }
}

/// A free band as offsets in the block that starts at `origin` and is `inline` wide.
fn local_band(band: (f32, f32), origin: f32, inline: f32) -> (f32, f32) {
    let start = (band.0 - origin).clamp(0.0, inline);
    let end = if band.1 < origin + inline {
        (band.1 - origin).clamp(start, inline)
    } else {
        inline
    };
    (start, end)
}
