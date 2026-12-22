// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Trial layouts: measure a box, then discard its fragments.

use super::LayoutCtx;
use crate::box_tree::StyleId;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::geometry::{PhysicalSize, WritingMode};
use crate::{BoxId, FragmentId};

/// What a trial layout found. The baselines are offsets from the border box.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Probed {
    pub(crate) size: PhysicalSize,
    pub(crate) first_baseline: Option<f32>,
    pub(crate) last_baseline: Option<f32>,
    mode: WritingMode,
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

    /// Border-box size on the inline axis of `mode`.
    pub(crate) fn inline_size(&self, mode: WritingMode) -> f32 {
        if mode.is_vertical() {
            self.size.height
        } else {
            self.size.width
        }
    }

    /// The baseline measured from the block-start edge of a container in `mode`.
    pub(crate) fn block_baseline(&self, mode: WritingMode, last: bool) -> Option<f32> {
        let value = if last {
            self.last_baseline.or(self.first_baseline)
        } else {
            self.first_baseline.or(self.last_baseline)
        }?;
        if self.mode.is_vertical() != mode.is_vertical() {
            return None;
        }
        if !mode.is_vertical() {
            return Some(value);
        }
        if self.mode.starts_right() == mode.starts_right() {
            Some(value)
        } else {
            Some(self.size.width - value)
        }
    }
}

impl LayoutCtx<'_> {
    /// Lay out `id` in its own formatting context and keep only the measurements.
    /// A container probes its child and then lays it out, so a repeated probe of the same
    /// key would double the cost at every nesting level.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(crate) fn probe(&mut self, id: BoxId, space: &ConstraintSpace) -> Probed {
        let style_id = self
            .boxes
            .get(id)
            .map_or(StyleId::default(), |b| b.style_id);
        let hash = self.cache_hash(id, style_id, space);
        if let Some(probed) = self.cache.measures.get_probed(id, hash) {
            return probed;
        }
        #[cfg(test)]
        {
            self.cache.measures.misses += 1;
        }
        let mark = self.fragments.mark();
        let oof_mark = self.oof_candidates.len();
        let prev_suppress = self.suppress_cache;
        self.suppress_cache = true;
        // Nobody takes the floats that leave the box of a trial, so a cached layout with some must
        // not pass for the one that the caller of an outer layout is waiting for.
        let outer_replay = std::mem::take(&mut self.float_replay);
        let fragment = self.layout_child(id, space, &mut ExclusionSpace::new());
        self.float_replay = outer_replay;
        let probed = self.measure_fragment(fragment);
        self.fragments.rollback(mark);
        self.oof_candidates.truncate(oof_mark);
        self.suppress_cache = prev_suppress;
        self.cache.measures.insert_probed(id, hash, probed);
        probed
    }

    pub(crate) fn measure_fragment(&self, id: FragmentId) -> Probed {
        let Some(fragment) = self.fragments.get(id) else {
            return Probed::default();
        };
        Probed {
            size: PhysicalSize {
                width: fragment.border_rect.width,
                height: fragment.border_rect.height,
            },
            first_baseline: fragment.first_baseline(),
            last_baseline: fragment.last_baseline(),
            mode: self
                .boxes
                .style(fragment.box_id)
                .map_or(WritingMode::HorizontalTb, |style| style.writing_mode),
        }
    }
}
