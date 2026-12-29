// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Band frames and the frame walk that finds evicted text near the screen.

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::bits::DenseBits;
use crate::evict::{EvictedInlines, ReshapeCandidate};
use crate::fragment::{Fragment, FragmentPayload, PartialLines};
use crate::query;
use crate::FragmentId;
use crate::LayoutEngine;
use crate::height_with_overflow;
use crate::intersects_range;

/// Layout position, scroll offset and visible rows that a fragment passes to its children, from
/// which their own position on screen and the text to keep shaped around them follow.
#[derive(Clone, Copy)]
pub(super) struct BandFrame {
    pub(super) y: f32,
    pub(super) scroll: f32,
    pub(super) band: (f32, f32),
}

/// How the frame of an evicted inline moves when a scroll offset changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FrameMotion {
    /// It stays in the same rows for the root scroll, so a band query finds it.
    Still,
    /// Only a non-root scroll moves it, so its stored y follows that scroll.
    Scrolled,
    /// A sticky, fixed or anchored frame moves it past the root's scroll.
    Moving,
}

impl BandFrame {
    fn at_root(viewport_height: f32) -> Self {
        let vh = viewport_height.max(1.0);
        Self {
            y: 0.0,
            scroll: 0.0,
            band: (-2.0 * vh, 3.0 * vh),
        }
    }
}

/// Visitor of the fragment walk. `visit` sees a fragment with its frame, and `descend` prunes
/// the walk below a fragment.
pub(super) trait FrameWalk {
    fn visit(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
        complex: bool,
    ) -> bool;
    fn descend(&mut self, id: FragmentId) -> bool;
}

/// Adapts a closure to the frame walk.
#[cfg(test)]
struct ClosureWalk<'a, F> {
    visit: &'a mut F,
}

#[cfg(test)]
impl<F> FrameWalk for ClosureWalk<'_, F>
where
    F: FnMut(FragmentId, &Fragment, BandFrame) -> bool,
{
    fn visit(&mut self, id: FragmentId, fragment: &Fragment, frame: BandFrame, _: bool) -> bool {
        (self.visit)(id, fragment, frame)
    }

    fn descend(&mut self, _: FragmentId) -> bool {
        true
    }
}

/// What an evicted-fragment walk does with a near candidate.
pub(super) enum NearSink<'a> {
    /// Mark that a reshape left an evicted inline to revisit.
    Pending(&'a mut bool),
    /// Collect the candidates of a view.
    Collect {
        cut_columns: &'a mut FxHashSet<FragmentId>,
        candidates: &'a mut Vec<ReshapeCandidate>,
    },
}

impl NearSink<'_> {
    fn record(
        &mut self,
        engine: &LayoutEngine,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
        is_complex: bool,
    ) {
        match self {
            Self::Pending(pending) => **pending = true,
            Self::Collect {
                cut_columns,
                candidates,
            } => engine.push_reshape_candidate(
                id,
                fragment,
                frame,
                is_complex,
                cut_columns,
                candidates,
            ),
        }
    }
}

/// Walks fragments for the evicted inlines they hold, recording them in the cache.
pub(super) struct EvictedWalk<'a> {
    pub(super) engine: &'a LayoutEngine,
    pub(super) cache: &'a mut EvictedInlines,
    pub(super) sink: NearSink<'a>,
}

impl FrameWalk for EvictedWalk<'_> {
    fn visit(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
        is_complex: bool,
    ) -> bool {
        if self
            .engine
            .record_evicted_fragment(self.cache, id, fragment, frame, is_complex)
        {
            self.sink
                .record(self.engine, id, fragment, frame, is_complex);
        }
        true
    }

    fn descend(&mut self, _: FragmentId) -> bool {
        true
    }
}

/// Walks the cached subtrees of moving complex frames for evicted inlines that need a reshape.
pub(super) struct CachedComplexWalk<'a> {
    pub(super) engine: &'a LayoutEngine,
    pub(super) moving_ids: &'a DenseBits,
    pub(super) subtrees: &'a DenseBits,
    pub(super) cut_columns: &'a mut FxHashSet<FragmentId>,
    pub(super) candidates: &'a mut Vec<ReshapeCandidate>,
}

impl FrameWalk for CachedComplexWalk<'_> {
    fn visit(&mut self, id: FragmentId, fragment: &Fragment, frame: BandFrame, _: bool) -> bool {
        if self.engine.is_evicted_fragment(id, fragment)
            && self.moving_ids.contains(id.index())
            && self.engine.is_near_candidate(id, fragment, frame)
        {
            self.engine.push_reshape_candidate(
                id,
                fragment,
                frame,
                true,
                self.cut_columns,
                self.candidates,
            );
        }
        true
    }

    fn descend(&mut self, id: FragmentId) -> bool {
        self.subtrees.contains(id.index())
    }
}

/// Columns lay their text out as one strip before they cut it, so its place there does not say
/// whether it ends up near the screen. Laying them out again keeps all of it shaped.
pub(super) const ALL_ROWS: (f32, f32) = (f32::NEG_INFINITY, f32::INFINITY);

pub(super) fn reshape_band_for(
    band: (f32, f32),
    keep: Option<(f32, f32)>,
    accum_scroll: f32,
    eviction_disabled: bool,
) -> (f32, f32) {
    if eviction_disabled {
        return (f32::NEG_INFINITY, f32::INFINITY);
    }
    match keep {
        Some((top, bottom)) => (
            band.0.min(top - accum_scroll),
            band.1.max(bottom - accum_scroll),
        ),
        None => band,
    }
}

impl LayoutEngine {
    pub(super) fn root_frame(&self) -> BandFrame {
        BandFrame::at_root(self.last_viewport.1)
    }

    /// The frame of `id` in the one that its parent has for it. What moves a box on screen and not
    /// in the layout counts as scrolling, and a fixed box does not scroll at all.
    pub(super) fn band_frame_at(
        &self,
        id: FragmentId,
        fragment: &Fragment,
        outer: BandFrame,
    ) -> BandFrame {
        let base = if fragment.is_fixed_position() {
            self.root_frame()
        } else {
            outer
        };
        let mut frame = BandFrame {
            y: outer.y + fragment.border_rect.y,
            ..base
        };
        if self.fragments.has_transforms() {
            if let Some(matrix) = self.fragments.transform(id) {
                frame.scroll -= matrix[5];
            }
        }
        if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
            self.apply_sticky_scroll(id, fragment, &mut frame);
        }
        if fragment.is_anchored() {
            frame.scroll -= query::anchor_scroll_shift(&self.fragments, id, &self.scroll).y;
        }
        frame
    }

    #[inline(never)]
    fn apply_sticky_scroll(&self, id: FragmentId, fragment: &Fragment, frame: &mut BandFrame) {
        if self.can_stick_near(fragment, *frame) {
            frame.scroll -= query::compute_sticky_offset(&self.fragments, id, &self.scroll).y;
        }
    }

    /// Whether `fragment` is sticky and may be near the screen. It only moves away from sides with
    /// an inset, inside its parent. Finding where it is reads all boxes around it several times.
    fn can_stick_near(&self, fragment: &Fragment, frame: BandFrame) -> bool {
        let FragmentPayload::Sticky(index) = fragment.payload() else {
            return false;
        };
        let Some(sticky) = self.fragments.sticky(index) else {
            return false;
        };
        let top = frame.y - frame.scroll;
        // The parts of a table stick inside of the table and not of their parent.
        // How far that is from here is not known.
        let parent = fragment.parent.filter(|_| !fragment.is_table_part());
        let parent = parent.and_then(|id| self.fragments.get(id));
        let (start, end) = parent.map_or(ALL_ROWS, |parent| {
            let start = top - fragment.border_rect.y;
            (start, start + height_with_overflow(parent, &self.fragments))
        });
        let highest = sticky.bottom.map_or(top, |_| top.min(start));
        let lowest = sticky.top.map_or(top, |_| top.max(end));
        let bottom = lowest + height_with_overflow(fragment, &self.fragments);
        highest <= frame.band.1 && bottom >= frame.band.0
    }

    pub(super) fn band_frame_inside(
        &self,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
    ) -> BandFrame {
        let is_root = Some(id) == self.fragments.root();
        if !fragment.clips_overflow() && !is_root {
            return frame;
        }
        let scroll = frame.scroll + self.scroll.get(id).y;
        if is_root {
            return BandFrame { scroll, ..frame };
        }
        let visual_y = frame.y - frame.scroll;
        let viewport = fragment.border_rect.height.max(1.0);
        let own = (visual_y - 2.0 * viewport, visual_y + 3.0 * viewport);
        let band = (frame.band.0.max(own.0), frame.band.1.min(own.1));
        BandFrame {
            scroll,
            band,
            ..frame
        }
    }

    /// The visit frame of a fragment, whether it is complex, and the frame its children see.
    fn frame_for(
        &self,
        id: FragmentId,
        fragment: &Fragment,
        outer: BandFrame,
        parent_complex: bool,
        is_root: bool,
        has_transforms: bool,
    ) -> (BandFrame, bool, BandFrame) {
        let complex = parent_complex
            || fragment.is_fixed_position()
            || fragment.is_anchored()
            || matches!(fragment.payload(), FragmentPayload::Sticky(_))
            || (has_transforms && self.fragments.transform(id).is_some())
            || (!is_root && fragment.clips_overflow());
        let frame = if complex {
            self.band_frame_at(id, fragment, outer)
        } else {
            BandFrame {
                y: outer.y + fragment.border_rect.y,
                ..outer
            }
        };
        let inside = if complex || is_root {
            self.band_frame_inside(id, fragment, frame)
        } else {
            frame
        };
        (frame, complex, inside)
    }

    /// Whether a frame scrolls by more than the root does, so a band query cannot place it.
    fn frame_moves(&self, frame: BandFrame) -> bool {
        let root_scroll = self
            .fragments
            .root()
            .map_or(0.0, |root| self.scroll.get(root).y);
        frame.scroll != root_scroll
    }

    /// The fragments that hold a transformed box, for the clipping boxes that scroll for one.
    pub(super) fn transformed_ancestors(&self) -> DenseBits {
        let mut bits = DenseBits::default();
        if !self.fragments.has_transforms() {
            return bits;
        }
        for index in 0..self.fragments.slot_count() {
            let Some(id) = FragmentId::from_index(index as u32) else {
                continue;
            };
            if self.fragments.transform(id).is_some() {
                self.mark_ancestors(id, &mut bits);
            }
        }
        bits
    }

    /// Add the fragments that hold `id` to `bits`, up to the first one that is there already.
    pub(super) fn mark_ancestors(&self, id: FragmentId, bits: &mut DenseBits) {
        let parent_of = |id| self.fragments.get(id).and_then(|fragment| fragment.parent);
        let mut current = parent_of(id);
        while let Some(step) = current {
            if !bits.insert(step.index()) {
                break;
            }
            current = parent_of(step);
        }
    }

    /// Whether a box that clips its overflow scrolls up and down, as `scroll_metrics` reports it.
    /// Scrolling it sideways leaves everything in the same rows.
    fn clip_scrolls(&self, id: FragmentId, fragment: &Fragment, transformed: &DenseBits) -> bool {
        let border = fragment.border(&self.fragments);
        let overflow = fragment.scroll_overflow(&self.fragments);
        let client_height = (fragment.border_rect.height - border.top - border.bottom).max(0.0);
        overflow.height > client_height || transformed.contains(id.index())
    }

    /// How the frame of `id` moves when a scroll offset changes. A box that is sticky, fixed,
    /// anchored or inside one moves with the root scroll. A clipping box that scrolls moves its
    /// contents only when that box scrolls, and a transformed box keeps its own offset.
    fn frame_motion_at(
        &self,
        id: FragmentId,
        frame: BandFrame,
        is_complex: bool,
        transformed: &DenseBits,
    ) -> FrameMotion {
        if !is_complex {
            return FrameMotion::Still;
        }
        let root = self.fragments.root();
        let mut scrolled = false;
        let mut current = Some(id);
        while let Some(step) = current {
            let Some(fragment) = self.fragments.get(step) else {
                break;
            };
            let sticky = matches!(fragment.payload(), FragmentPayload::Sticky(_));
            if sticky || fragment.is_anchored() || fragment.is_fixed_position() {
                return FrameMotion::Moving;
            }
            // Only the entry's ancestors can scroll it, and the root's scroll moves every entry.
            if step != id
                && Some(step) != root
                && fragment.clips_overflow()
                && self.clip_scrolls(step, fragment, transformed)
            {
                scrolled = true;
            }
            current = fragment.parent;
        }
        if scrolled || self.frame_moves(frame) {
            FrameMotion::Scrolled
        } else {
            FrameMotion::Still
        }
    }

    /// The frame and complex flag that the walk gives `id`, found through its ancestors alone.
    pub(super) fn frame_of(&self, id: FragmentId) -> Option<(BandFrame, bool)> {
        let root = self.fragments.root()?;
        let has_transforms = self.fragments.has_transforms();
        let mut chain: SmallVec<[FragmentId; 16]> = SmallVec::new();
        let mut current = Some(id);
        while let Some(step) = current {
            chain.push(step);
            if step == root {
                break;
            }
            current = self
                .fragments
                .get(step)
                .and_then(|fragment| fragment.parent);
        }
        if chain.last() != Some(&root) {
            return None;
        }
        let mut outer = self.root_frame();
        let mut parent_complex = false;
        for &step in chain.iter().rev() {
            let fragment = self.fragments.get(step)?;
            let is_root = step == root;
            let (frame, complex, inside) = self.frame_for(
                step,
                fragment,
                outer,
                parent_complex,
                is_root,
                has_transforms,
            );
            if step == id {
                return Some((frame, complex));
            }
            parent_complex = complex;
            outer = inside;
        }
        None
    }

    /// Call `visit` for every fragment, parents first, with the frame that it is in. It returns
    /// whether to go on inside the fragment.
    #[cfg(test)]
    pub(super) fn visit_frames(
        &self,
        mut visit: impl FnMut(FragmentId, &Fragment, BandFrame) -> bool,
    ) {
        let mut walk = ClosureWalk { visit: &mut visit };
        self.visit_frames_where(&mut walk);
    }

    /// Call `walk` for every fragment, parents first, with the frame that it is in.
    #[inline(never)]
    pub(super) fn visit_frames_where(&self, walk: &mut impl FrameWalk) {
        let Some(root) = self.fragments.root() else {
            return;
        };
        let mut stack: Vec<(FragmentId, BandFrame, bool)> = Vec::with_capacity(64);
        stack.push((root, self.root_frame(), false));
        self.visit_frames_with_stack(&mut stack, walk);
    }

    #[inline(never)]
    pub(super) fn visit_frames_with_stack(
        &self,
        stack: &mut Vec<(FragmentId, BandFrame, bool)>,
        walk: &mut impl FrameWalk,
    ) {
        let root = self.fragments.root();
        let has_transforms = self.fragments.has_transforms();
        while let Some((id, outer, parent_complex)) = stack.pop() {
            #[cfg(test)]
            crate::lookup_steps::record();
            let Some(fragment) = self.fragments.get(id) else {
                continue;
            };
            let (frame, complex, inside) = self.frame_for(
                id,
                fragment,
                outer,
                parent_complex,
                Some(id) == root,
                has_transforms,
            );
            if !walk.visit(id, fragment, frame, complex) {
                continue;
            }
            let first = stack.len();
            for child in self.fragments.children(id) {
                if walk.descend(child) {
                    stack.push((child, inside, complex));
                }
            }
            stack[first..].reverse();
        }
    }

    /// Whether text has to have its lines where it is now. They can reach out of its box, as those
    /// of a whole page do if it is only as tall as the screen.
    pub(super) fn is_near(&self, text: &Fragment, frame: BandFrame) -> bool {
        let height = height_with_overflow(text, &self.fragments);
        self.is_near_at(frame.y, height, frame.scroll, frame.band)
    }

    pub(super) fn is_near_at(&self, y: f32, height: f32, scroll: f32, band: (f32, f32)) -> bool {
        let is_kept = |rows| intersects_range(y, height, rows);
        self.inline_eviction_disabled
            || self.inline_keep_extent.is_some_and(is_kept)
            || intersects_range(y - scroll, height, band)
    }

    /// The kept rows of a partial text, when `fragment` has only some of its lines.
    pub(super) fn partial_lines(
        &self,
        id: FragmentId,
        fragment: &Fragment,
    ) -> Option<PartialLines> {
        matches!(fragment.payload(), FragmentPayload::LineRange { .. })
            .then(|| self.fragments.partial_lines(id))
            .flatten()
    }

    /// Whether `fragment` is an evicted or partly kept inline that a reshape must revisit.
    fn is_evicted_fragment(&self, id: FragmentId, fragment: &Fragment) -> bool {
        matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
            || self.partial_lines(id, fragment).is_some()
    }

    /// Record an evicted inline in `cache`, returning whether it is a near candidate.
    pub(super) fn record_evicted_fragment(
        &self,
        cache: &mut EvictedInlines,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
        is_complex: bool,
    ) -> bool {
        if !self.is_evicted_fragment(id, fragment) {
            return false;
        }
        self.insert_evicted(cache, id, frame, is_complex);
        self.is_near_candidate(id, fragment, frame)
    }

    /// Add an evicted inline to `cache`, which has to follow the current scroll already.
    pub(super) fn insert_evicted(
        &self,
        cache: &mut EvictedInlines,
        id: FragmentId,
        frame: BandFrame,
        is_complex: bool,
    ) {
        let motion = self.frame_motion_at(id, frame, is_complex, &cache.transformed);
        let rows = (frame.y, self.root_row(frame));
        cache.insert_entry(id, rows, is_complex, motion, &self.fragments);
    }

    /// Where a frame is in the rows that the root scrolls. Only another scroll changes that.
    pub(super) fn root_row(&self, frame: BandFrame) -> f32 {
        let root = self.fragments.root();
        let root_scroll = root.map_or(0.0, |root| self.scroll.get(root).y);
        frame.y - (frame.scroll - root_scroll)
    }

    /// Whether a partial text needs its lines laid out again for the current view.
    fn partial_needs_reshape(&self, partial: PartialLines, frame: BandFrame) -> bool {
        if self.inline_eviction_disabled {
            return true;
        }
        let abs_y = frame.y - frame.scroll;
        let band = self.reshape_band(frame);
        let needed = (band.0 - abs_y, band.1 - abs_y);
        needed.0 < partial.keep_top || needed.1 > partial.keep_bottom
    }

    /// Whether a fragment of the current tree is an evicted or partial text to reshape now.
    pub(super) fn is_near_candidate(
        &self,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
    ) -> bool {
        match self.partial_lines(id, fragment) {
            Some(partial) => self.partial_needs_reshape(partial, frame),
            None => self.is_near(fragment, frame),
        }
    }

    pub(super) fn push_reshape_candidate(
        &self,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
        is_complex: bool,
        cut_columns: &mut FxHashSet<FragmentId>,
        candidates: &mut Vec<ReshapeCandidate>,
    ) {
        let is_cut = self.is_cut(fragment);
        match is_cut.then(|| self.outermost_columns(id)).flatten() {
            Some(columns) if cut_columns.insert(columns) => {
                candidates.push(ReshapeCandidate {
                    id: columns,
                    frame,
                    band: ALL_ROWS,
                    is_complex,
                    cacheable: false,
                });
            }
            Some(_) => {}
            None => candidates.push(ReshapeCandidate {
                id,
                frame,
                band: self.reshape_band(frame),
                is_complex,
                cacheable: true,
            }),
        }
    }

    fn reshape_band(&self, frame: BandFrame) -> (f32, f32) {
        let (keep, disabled) = (self.inline_keep_extent, self.inline_eviction_disabled);
        reshape_band_for(frame.band, keep, frame.scroll, disabled)
    }
}
