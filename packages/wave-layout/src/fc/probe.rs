// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Trial layouts: measure a box, then discard its fragments.

use super::LayoutCtx;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fragment::LineBox;
use crate::geometry::{PhysicalSize, WritingMode};
use crate::{BoxId, FragmentId};

/// What a trial layout found. The baselines are offsets from the border box.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Probed {
    pub(crate) size: PhysicalSize,
    pub(crate) first_baseline: Option<f32>,
    pub(crate) last_baseline: Option<f32>,
    /// Distance from the left edge to the baseline of the first and last own line.
    vertical_baselines: Option<(f32, f32)>,
}

impl Probed {
    /// Border-box size on the block axis of `mode`.
    pub(crate) fn block_size(&self, mode: WritingMode) -> f32 {
        if mode.is_vertical() {
            self.size.width
        } else {
            self.size.height
        }
    }

    /// The baseline measured from the block-start edge of a container in `mode`.
    pub(crate) fn block_baseline(&self, mode: WritingMode, last: bool) -> Option<f32> {
        if !mode.is_vertical() {
            return if last {
                self.last_baseline.or(self.first_baseline)
            } else {
                self.first_baseline.or(self.last_baseline)
            };
        }
        let (first_line, last_line) = self.vertical_baselines?;
        let from_left = if last { last_line } else { first_line };
        if matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl) {
            Some((self.size.width - from_left).max(0.0))
        } else {
            Some(from_left)
        }
    }
}

impl LayoutCtx<'_> {
    /// Lay out `id` in its own formatting context and keep only the measurements.
    ///
    /// Results are cached for the pass. A nested container probes its child and then lays it
    /// out, so without the cache the cost doubles at every level.
    pub(crate) fn probe(&mut self, id: BoxId, space: &ConstraintSpace) -> Probed {
        let key = (id, space.layout_cache_hash());
        if let Some(probed) = self.probes.get(&key) {
            return *probed;
        }
        let mark = self.fragments.mark();
        let oof_mark = self.oof_candidates.len();
        let prev_suppress = self.suppress_cache;
        self.suppress_cache = true;
        let fragment = self.layout_child(id, space, &mut ExclusionSpace::new());
        let probed = self.measure_fragment(fragment);
        self.fragments.rollback(mark);
        self.oof_candidates.truncate(oof_mark);
        self.suppress_cache = prev_suppress;
        self.probes.insert(key, probed);
        probed
    }

    pub(crate) fn measure_fragment(&self, id: FragmentId) -> Probed {
        let Some(fragment) = self.fragments.get(id) else {
            return Probed::default();
        };
        let from_left = |line: &LineBox| line.rect.x + line.rect.width - line.ascent;
        let lines = self.fragments.lines_for(fragment);
        Probed {
            size: PhysicalSize {
                width: fragment.border_rect.width,
                height: fragment.border_rect.height,
            },
            first_baseline: fragment.first_baseline(),
            last_baseline: fragment.last_baseline(),
            vertical_baselines: lines
                .first()
                .zip(lines.last())
                .map(|(first, last)| (from_left(first), from_left(last))),
        }
    }
}
