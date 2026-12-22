// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Floats among inline content. Their size does not depend on the lines, so they are laid out
//! first. Each goes at the top of the line that reaches it if it fits there, else below it.

use super::inner::{local_band, FIT_SLACK};
use crate::context::{ExclusionSnapshot, ExclusionSpace, FloatBandSide, FloatExclusion};
use crate::fc::block::clear_flags;
use crate::geometry::{Direction, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize};
use crate::style_extract::{BoxStyle, ClearSide, FloatSide};

/// A float among inline content, laid out but not yet at its final position.
#[derive(Clone, Copy)]
pub(super) struct LineFloat {
    size: LogicalSize,
    margin: LogicalEdges,
    side: FloatBandSide,
    clear: ClearSide,
    placed: Option<PlacedFloat>,
}

#[derive(Clone, Copy)]
struct PlacedFloat {
    /// Margin box position from the content edge of the inline formatting context.
    origin: LogicalPoint,
    before: ExclusionSnapshot,
}

/// Where the content box of an inline formatting context lies among the exclusions.
#[derive(Clone, Copy)]
pub(super) struct FloatFrame {
    pub(super) inline_origin: f32,
    pub(super) block_origin: f32,
    pub(super) inline: f32,
    pub(super) direction: Direction,
}

impl LineFloat {
    pub(super) fn new(
        size: LogicalSize,
        margin: LogicalEdges,
        style: &BoxStyle,
        direction: Direction,
    ) -> Self {
        let at_end = (style.float == FloatSide::Right) == (direction == Direction::Ltr);
        Self {
            size,
            margin,
            side: if at_end {
                FloatBandSide::Right
            } else {
                FloatBandSide::Left
            },
            clear: style.clear,
            placed: None,
        }
    }

    pub(super) fn is_placed(&self) -> bool {
        self.placed.is_some()
    }

    /// The border box position from the content edge, before relative positioning.
    pub(super) fn border_origin(&self) -> Option<LogicalPoint> {
        self.placed.map(|placed| LogicalPoint {
            inline: placed.origin.inline + self.margin.inline_start,
            block: placed.origin.block + self.margin.block_start,
        })
    }

    pub(super) fn outer_inline(&self) -> f32 {
        (self.size.inline + self.margin.inline_start + self.margin.inline_end).max(0.0)
    }

    fn outer_block(&self) -> f32 {
        (self.size.block + self.margin.block_start + self.margin.block_end).max(0.0)
    }

    /// Place the float at `block` or, where it does not fit, at the first position below.
    pub(super) fn place(&mut self, frame: FloatFrame, exclusions: &mut ExclusionSpace, block: f32) {
        let before = exclusions.snapshot();
        let (inline_size, block_size) = (self.outer_inline(), self.outer_block());
        let (clear_start, clear_end) = clear_flags(self.clear, frame.direction);
        let mut at = frame.block_origin + block;
        if clear_start || clear_end {
            at = exclusions.clearance_offset(clear_start, clear_end, at);
        }
        at = at.max(exclusions.max_float_block_start());
        let (at, start, end) = find_float_band(frame, exclusions, at, inline_size, block_size);
        let inline = match self.side {
            FloatBandSide::Left => start,
            FloatBandSide::Right => (end - inline_size).max(start),
        };
        exclusions.add_float(FloatExclusion {
            rect: LogicalRect {
                origin: LogicalPoint {
                    inline: frame.inline_origin + inline,
                    block: at,
                },
                size: LogicalSize {
                    inline: inline_size,
                    block: block_size,
                },
            },
            side: self.side,
        });
        self.placed = Some(PlacedFloat {
            origin: LogicalPoint {
                inline,
                block: at - frame.block_origin,
            },
            before,
        });
    }

    /// Undo the placement, since the line broke before this float. Undoing the first float after
    /// the break also removes the exclusions of the ones that follow it.
    pub(super) fn withdraw(&mut self, exclusions: &mut ExclusionSpace) {
        if let Some(placed) = self.placed.take() {
            exclusions.restore(placed.before);
        }
    }
}

/// The first position at or below `at` with room for the margin box, and the free inline range
/// there. A box wider than the content box only has to clear every float beside it.
fn find_float_band(
    frame: FloatFrame,
    exclusions: &ExclusionSpace,
    at: f32,
    inline: f32,
    block: f32,
) -> (f32, f32, f32) {
    let needed = inline.min(frame.inline);
    let mut at = at;
    for _ in 0..=exclusions.len() {
        let container = (frame.inline_origin, frame.inline_origin + frame.inline);
        let band = exclusions.available_band(at, block.max(FIT_SLACK), container);
        let (start, end) = local_band(band, frame.inline_origin, frame.inline);
        if end - start >= needed - FIT_SLACK {
            return (at, start, end);
        }
        let Some(next) = exclusions.next_float_end(at) else {
            break;
        };
        at = next;
    }
    (at.max(exclusions.max_float_block_end()), 0.0, frame.inline)
}
