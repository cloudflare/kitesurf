// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Floats, clearance and bands in one block formatting context, without boxes or fragments. The
//! arithmetic follows `fc/block.rs` and `fc/inline/floats.rs`, because the results have to be
//! equal to the last bit.

use crate::context::{ExclusionSpace, FloatBandSide, FloatExclusion};
use crate::fc::block::clear_flags;
use crate::geometry::{Direction, LogicalPoint, LogicalRect, LogicalSize};
use crate::style_extract::{BoxStyle, ClearSide, FloatSide};

/// The same slack as `fc/inline.rs` uses for a band that just fits.
pub const FIT_SLACK: f32 = 1e-3;

/// The margin box of a float, and where its border box starts inside it.
#[derive(Clone, Copy, Debug, Default)]
pub struct MarginBox {
    pub inline: f32,
    pub block: f32,
    pub inline_start: f32,
    pub block_start: f32,
}

/// The inline band of the block whose content is being laid out, in the coordinates of the
/// formatting context.
#[derive(Clone, Copy, Debug, Default)]
pub struct Band {
    pub origin: f32,
    pub inline: f32,
}

/// The floats of one block formatting context, and the band of the block being walked.
#[derive(Clone, Debug)]
pub struct Floats {
    space: ExclusionSpace,
    band: Band,
    direction: Direction,
    /// The old engine placed some floats of this context, so their ends are unknown.
    old: bool,
}

impl Floats {
    pub fn new(band: Band, direction: Direction) -> Self {
        Self {
            space: ExclusionSpace::new(),
            band,
            direction,
            old: false,
        }
    }

    /// Note that the old engine laid out floats that this space does not hold.
    pub fn note_old(&mut self) {
        self.old = true;
    }

    pub fn has_old(&self) -> bool {
        self.old
    }

    /// The exclusions of this context, for the line breaker.
    pub fn space_mut(&mut self) -> &mut ExclusionSpace {
        &mut self.space
    }

    /// The exclusions of this context, as they are stored.
    pub fn exclusions(&self) -> &[FloatExclusion] {
        self.space.floats_from(0)
    }

    /// Take the exclusion space out, leaving an empty one, for a layout that returns it.
    pub(super) fn take_exclusions(&mut self) -> ExclusionSpace {
        std::mem::replace(&mut self.space, ExclusionSpace::new())
    }

    /// Replace the exclusion space with one the old engine laid the same context out with.
    pub(super) fn replace_exclusions(&mut self, space: ExclusionSpace) {
        self.space = space;
    }

    /// Whether the first `count` floats end at or above `y`, so a box there meets none.
    pub fn ends_above_before(&self, count: usize, y: f32) -> bool {
        self.exclusions()
            .iter()
            .take(count)
            .all(|exclusion| exclusion.rect.origin.block + exclusion.rect.size.block <= y)
    }

    /// Take the exclusions the old engine placed for a block the sweep left to it.
    pub fn adopt(&mut self, exclusions: ExclusionSpace) {
        self.space = exclusions;
    }

    /// The band of the block whose children are about to be laid out.
    pub fn set_band(&mut self, band: Band) {
        self.band = band;
    }

    /// The direction of the block whose children are about to be laid out.
    pub fn set_direction(&mut self, direction: Direction) {
        self.direction = direction;
    }

    pub fn len(&self) -> usize {
        self.space.len()
    }

    pub fn is_empty(&self) -> bool {
        self.space.is_empty()
    }

    /// The free inline range at `y` for a box `height` high, in the block's own coordinates.
    pub fn band(&self, y: f32, height: f32) -> (f32, f32) {
        if self.space.ends_above(y) {
            return (0.0, self.band.inline);
        }
        let within = (self.band.origin, self.band.origin + self.band.inline);
        let free = self.space.available_band(y, height, within);
        local_band(free, self.band.origin, self.band.inline)
    }

    /// The end of every float, for the height of the context that holds them.
    pub fn end(&self) -> f32 {
        if self.old {
            f32::INFINITY
        } else {
            self.space.max_float_block_end()
        }
    }

    /// Whether a box at `y` sees a narrower band at some height than at height one.
    pub fn needs_height(&self, y: f32) -> bool {
        // Every band at `y` is the whole one when no float reaches down to it.
        if self.space.ends_above(y) {
            return false;
        }
        let within = (self.band.origin, self.band.origin + self.band.inline);
        self.space.available_band(y, 1.0, within)
            != self.space.available_band(y, f32::INFINITY, within)
    }

    /// Where a box with a context of its own fits beside the floats: its block position and its
    /// local inline band. `margins` may overlap floats, so each only counts where it reaches past
    /// them. This is `local_float_band` of `fc/block.rs`.
    pub fn band_for_block(
        &self,
        start: f32,
        inline: f32,
        block: f32,
        margins: (f32, f32),
    ) -> (f32, f32, f32) {
        let within = (self.band.origin, self.band.origin + self.band.inline);
        // An empty space always yields the whole band, clamped as find_band_for_box does.
        if self.space.is_empty() {
            let (local_start, local_end) = self.margin_band(within.0, within.1, margins);
            if inline > within.1.max(within.0) - within.0 {
                return (start.max(0.0), local_start, local_end);
            }
            if local_end - local_start >= inline - FIT_SLACK
                || inline + margins.0 + margins.1 > self.band.inline
                || start >= 0.0
            {
                return (start, local_start, local_end);
            }
            return (0.0, local_start, local_end);
        }
        let max_end = self.space.max_float_block_end();
        let needed = block.max(1.0);
        let too_wide = inline + margins.0 + margins.1 > self.band.inline;
        let mut at = start;
        loop {
            let (y, gs, ge) = self.space.find_band_for_box(at, inline, needed, within);
            let (local_start, local_end) = self.margin_band(gs, ge, margins);
            if local_end - local_start >= inline - FIT_SLACK || too_wide || y >= max_end {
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
        // The same clamp as `f32::clamp`, without the panic on a band that is not a range.
        let mut start = start - self.band.origin;
        if start < 0.0 {
            start = 0.0;
        }
        if start > inline {
            start = inline;
        }
        let end = (end - self.band.origin).min(inline);
        if margins.0 == 0.0 && margins.1 == 0.0 {
            let start = start.max(0.0);
            return (start, end.max(start));
        }
        if start <= 0.0 && end >= inline {
            return (margins.0, (inline - margins.1).max(margins.0));
        }
        let start = start.max(margins.0);
        (start, end.min(inline - margins.1).max(start))
    }

    /// Place a float whose size is known and record its exclusion. Returns the border box origin
    /// relative to the content box of the block that holds it, as `layout_float` does.
    pub fn place(
        &mut self,
        style: &BoxStyle,
        margin_box: MarginBox,
        cursor: f32,
        pending: f32,
    ) -> (f32, f32) {
        self.place_float(style, margin_box, cursor, pending, None)
    }

    /// Place a float that a later margin can still move. `margin` is the collapsed margin its
    /// block already counts.
    pub fn place_open(
        &mut self,
        style: &BoxStyle,
        margin_box: MarginBox,
        cursor: f32,
        pending: f32,
        margin: f32,
    ) -> (f32, f32) {
        self.place_float(style, margin_box, cursor, pending, Some(margin))
    }

    fn place_float(
        &mut self,
        style: &BoxStyle,
        margin_box: MarginBox,
        cursor: f32,
        pending: f32,
        open_margin: Option<f32>,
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
        match open_margin {
            Some(margin) => self
                .space
                .add_open_float(FloatExclusion { rect, side }, margin),
            None => self.space.add_float(FloatExclusion { rect, side }),
        }
        (
            inline + margin_box.inline_start,
            band_y + margin_box.block_start,
        )
    }

    /// The block position after clearing the sides that `style.clear` names.
    pub fn clearance(&self, style: &BoxStyle, y: f32) -> f32 {
        self.clearance_of(style.clear, y)
    }

    pub fn clearance_of(&self, clear: ClearSide, y: f32) -> f32 {
        self.clearance_of_before(clear, y, self.len())
    }

    /// Clearing against only the first `limit` floats, as `fc/block.rs` does at entry.
    pub fn clearance_of_before(&self, clear: ClearSide, y: f32, limit: usize) -> f32 {
        let (clear_start, clear_end) = clear_flags(clear, self.direction);
        if !clear_start && !clear_end {
            return y;
        }
        self.space
            .clearance_offset_before(clear_start, clear_end, y, limit)
    }

    /// Whether clearing the sides reaches a float below `y`.
    pub fn clears_below(&self, clear: ClearSide, y: f32) -> bool {
        self.clears_below_before(clear, y, self.len())
    }

    pub fn clears_below_before(&self, clear: ClearSide, y: f32, limit: usize) -> bool {
        if self.space.is_empty() {
            return false;
        }
        self.clearance_of_before(clear, y, limit) > y
    }

    /// Whether clearing the sides of `style` clears a float that a margin can still move.
    pub fn clears_open(&self, style: &BoxStyle) -> bool {
        self.clears_open_of(style.clear)
    }

    pub fn clears_open_of(&self, clear: ClearSide) -> bool {
        self.clears_open_of_before(clear, self.len())
    }

    pub fn clears_open_of_before(&self, clear: ClearSide, limit: usize) -> bool {
        // A settled space has no open float that a margin could still move.
        if self.space.is_settled() {
            return false;
        }
        let (clear_start, clear_end) = clear_flags(clear, self.direction);
        self.space
            .clears_open_float_before(clear_start, clear_end, limit)
    }

    /// Fix the open floats in place now that `margin` is final. Returns whether any moved.
    pub fn settle(&mut self, margin: f32) -> bool {
        self.space.settle(margin)
    }

    /// Move the open floats to where they sit if their block's top margin sums to `margin`.
    pub fn move_open_floats(&mut self, margin: f32) {
        self.space.move_open_floats(margin);
    }

    pub fn is_settled(&self) -> bool {
        self.space.is_settled()
    }

    /// Remember the floats tracked so far, to return to them with `restore`.
    pub fn snapshot(&self) -> crate::context::ExclusionSnapshot {
        self.space.snapshot()
    }

    pub fn restore(&mut self, snapshot: crate::context::ExclusionSnapshot) {
        self.space.restore(snapshot);
    }

    /// The bytes this state keeps, so that a stop can report its size.
    pub fn state_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.space.len() * std::mem::size_of::<FloatExclusion>()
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
