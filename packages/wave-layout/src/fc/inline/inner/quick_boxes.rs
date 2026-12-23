// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line bands beside floats for the quick path, from the old engine's pure helpers.

use super::*;
use super::{first_item_retry, line_band};
use crate::context::ExclusionSpace;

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
