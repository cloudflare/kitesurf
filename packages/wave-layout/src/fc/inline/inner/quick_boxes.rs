// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line bands beside floats for the quick path, from the old engine's pure helpers.

use super::*;
use super::plain::{AtomicPos, AtomicSpec};
use super::{first_item_retry, line_band};
use crate::context::ExclusionSpace;

/// One atomic box of a paragraph, in the order its item comes in the line.
#[derive(Clone, Copy, Debug)]
pub(super) struct AtomicItem {
    pub(super) node: NodeId,
    pub(super) margin_left: f32,
    pub(super) baseline: f32,
}

/// One atomic event of the paragraph, kept out of the event list so events stay small.
#[derive(Clone, Copy)]
pub(super) struct AtomicEvent {
    pub(super) width: f32,
    pub(super) over: f32,
    pub(super) under: f32,
    pub(super) line_height: f32,
    pub(super) base: BaselineShift,
    pub(super) break_after: bool,
    pub(super) node: NodeId,
    pub(super) margin_left: f32,
    pub(super) baseline: f32,
}

/// Where the quick line breaker writes the atomic boxes it places.
pub(super) struct Boxes<'a> {
    pub(super) positions: &'a mut Vec<AtomicPos>,
    pub(super) origin: (f32, f32),
}

pub(super) struct AtomicOut<'a, 'b> {
    pub(super) items: &'a [AtomicItem],
    pub(super) positions: &'b mut Vec<AtomicPos>,
    pub(super) origin: (f32, f32),
}

/// The inline size, baseline extents and height of an atomic box in a left-to-right line.
pub(super) fn atomic_metrics(spec: &AtomicSpec) -> (f32, f32, f32, f32) {
    let m = spec.margins;
    let width = spec.size.width + m.left + m.right;
    let over = m.top + spec.baseline;
    let under = spec.size.height + m.bottom - spec.baseline;
    (width, over, under, m.top + spec.size.height + m.bottom)
}

pub(super) struct FloatBand<'a> {
    pub(super) space: &'a mut ExclusionSpace,
    pub(super) origin: f32,
    pub(super) block_origin: f32,
}

impl FloatBand<'_> {
    pub(super) fn band(&mut self, at: f32, step: f32, inline: f32) -> (f32, f32) {
        line_band(self.space, at, step, self.origin, inline)
    }

    pub(super) fn next_band(&mut self, at: f32, step: f32, inline: f32) -> f32 {
        let within = (self.origin, self.origin + inline);
        let (next, _, _) = self.space.find_band_for_box(at, FIT_SLACK, step, within);
        next
    }

    pub(super) fn retry(
        &mut self,
        at: f32,
        width: f32,
        band_width: f32,
        first_indent: f32,
        step: f32,
        inline: f32,
    ) -> Option<f32> {
        let within = (self.origin, self.origin + inline);
        first_item_retry(
            self.space,
            at,
            width,
            band_width,
            first_indent,
            step,
            within,
        )
    }
}
