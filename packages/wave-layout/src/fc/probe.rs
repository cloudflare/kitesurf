// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Trial layouts: measure a box, then discard its fragments.

use super::{LayoutCtx, LayoutMark};
use crate::box_tree::StyleId;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::geometry::{PhysicalSize, WritingMode};
use crate::style_extract::BoxStyle;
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
    /// Whether two probes hold the same bits, so one pooled value answers for both.
    pub(crate) fn same_bits(&self, other: &Self) -> bool {
        self.size.width.to_bits() == other.size.width.to_bits()
            && self.size.height.to_bits() == other.size.height.to_bits()
            && self.first_baseline.map(f32::to_bits) == other.first_baseline.map(f32::to_bits)
            && self.last_baseline.map(f32::to_bits) == other.last_baseline.map(f32::to_bits)
            && self.mode == other.mode
    }

    /// A hash of the bits that [`Self::same_bits`] compares.
    pub(crate) fn bits_hash(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |bits: u32| {
            hash ^= u64::from(bits);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(self.size.width.to_bits());
        mix(self.size.height.to_bits());
        mix(self.first_baseline.map_or(u32::MAX, f32::to_bits));
        mix(self.last_baseline.map_or(u32::MAX, f32::to_bits));
        mix(self.mode as u32);
        hash
    }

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

/// A trial layout that can still become the one on the page. Its fragments are the last ones, and
/// nothing that has to stay may come after them until it is clear whether they do.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Trial {
    pub(crate) fragment: FragmentId,
    pub(crate) first_left: usize, // The first of the positioned boxes that it left to wait.
    pub(crate) left: usize,
    mark: LayoutMark,
}

impl LayoutCtx<'_> {
    /// Lay out `id` in its own formatting context and keep only the measurements.
    /// A container probes its child and then lays it out, so a repeated probe of the same
    /// key would double the cost at every nesting level.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(crate) fn probe(&mut self, id: BoxId, space: &ConstraintSpace) -> Probed {
        let hash = self.trial_hash(id, space);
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

    fn trial_hash(&self, id: BoxId, space: &ConstraintSpace) -> u64 {
        let style_id = self
            .boxes
            .get(id)
            .map_or(StyleId::default(), |b| b.style_id);
        self.cache_hash(id, style_id, space)
    }

    /// Like `probe`, for a layout that the box is likely to end up with. There is no trial to keep
    /// if an earlier one has the answer.
    pub(crate) fn try_out(
        &mut self,
        id: BoxId,
        space: &ConstraintSpace,
    ) -> (Probed, Option<Trial>) {
        let hash = self.trial_hash(id, space);
        if let Some(probed) = self.cache.measures.get_probed(id, hash) {
            return (probed, None);
        }
        #[cfg(test)]
        {
            self.cache.measures.misses += 1;
        }
        let mark = self.mark();
        let outer_replay = std::mem::take(&mut self.float_replay);
        let was_trying = std::mem::replace(&mut self.is_trying, true);
        let fragment = self.layout_child(id, space, &mut ExclusionSpace::new());
        self.is_trying = was_trying;
        self.float_replay = outer_replay;
        let probed = self.measure_fragment(fragment);
        self.cache.measures.insert_probed(id, hash, probed);
        let trial = Trial {
            fragment,
            first_left: mark.waiting,
            left: self.oof_candidates.len() - mark.waiting,
            mark,
        };
        (probed, Some(trial))
    }

    /// Throw a trial away, with all that was laid out after it. What it copied is noted already, so
    /// this loses nothing that an edit in one of the boxes has to know.
    pub(crate) fn give_up(&mut self, trial: Trial) {
        self.free_since(trial.mark);
    }

    /// The fragment of a trial that is the layout of its box after all. Sticky boxes read the size
    /// of the boxes around them, which nobody knows during a trial, so one with them has to go.
    pub(crate) fn settle(&mut self, trial: Trial, can_stay: bool) -> Option<FragmentId> {
        if self.can_settle(trial, can_stay) {
            return Some(trial.fragment);
        }
        self.give_up(trial);
        None
    }

    /// Whether a trial can be the layout of its box, without giving it up.
    pub(crate) fn can_settle(&self, trial: Trial, can_stay: bool) -> bool {
        can_stay && !self.has_sticky_since(trial.mark)
    }

    pub(crate) fn measure_fragment(&self, id: FragmentId) -> Probed {
        let Some(fragment) = self.fragments.get(id) else {
            return Probed::default();
        };
        let style = self.boxes.style(fragment.box_id);
        let has_baselines = !style.is_some_and(BoxStyle::hides_baselines);
        Probed {
            size: PhysicalSize {
                width: fragment.border_rect.width,
                height: fragment.border_rect.height,
            },
            first_baseline: fragment.first_baseline().filter(|_| has_baselines),
            last_baseline: fragment.last_baseline().filter(|_| has_baselines),
            mode: style.map_or(WritingMode::HorizontalTb, |style| style.writing_mode),
        }
    }
}
