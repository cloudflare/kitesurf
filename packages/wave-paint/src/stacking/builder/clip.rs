// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Legacy clip rects, overflow clip axes and effective clip info per fragment.
use style::values::computed::LengthOrAuto;
use style::values::generics::ClipRectOrAuto;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{Piece, Rounded};

use super::super::clip::{absolute_padding_rect, legacy_clip_info, open_unclipped_axes};
use super::super::fragments::{FragmentState, LEGACY_ABSENT, LEGACY_PRESENT};
use super::super::plan::ClipInfo;
use super::super::scratch::PlanScratch;
use super::super::stylo::{FACT_ABS_CLIP, FACT_CLIPS_X, FACT_CLIPS_Y, FACT_STYLE_PRESENT};
use super::PlanBuilder;

impl<'a> PlanBuilder<'a> {
    fn resolve_legacy_clip(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        state: &mut FragmentState,
    ) -> Option<PhysicalRect> {
        if self.style_facts(id, state) & FACT_ABS_CLIP == 0 {
            return None;
        }
        let clip = self.styles?.with_style(self.view, id, |cv| {
            let ClipRectOrAuto::Rect(rect) = &cv.get_effects().clip else {
                return None;
            };
            let resolve = |component: &LengthOrAuto, fallback: f32| match component {
                LengthOrAuto::Auto => fallback,
                LengthOrAuto::LengthPercentage(length) => length.px(),
            };
            let Rounded(border) = self.view.border_box(id)?;
            let width = border.width;
            let height = border.height;
            let left = resolve(&rect.left, 0.0);
            let top = resolve(&rect.top, 0.0);
            let right = resolve(&rect.right, width).max(left);
            let bottom = resolve(&rect.bottom, height).max(top);
            Some(PhysicalRect {
                x: origin.x + left,
                y: origin.y + top,
                width: right - left,
                height: bottom - top,
            })
        });
        clip.flatten()
    }

    pub(super) fn legacy_clip_for(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> Option<PhysicalRect> {
        if !self.view.is_positioned(id) {
            return None;
        }
        match scratch.state.legacy_clip_state(id) {
            LEGACY_PRESENT => return scratch.state.legacy_clip_rect(id),
            LEGACY_ABSENT => return None,
            _ => {}
        }
        let rect = self.resolve_legacy_clip(id, origin, &mut scratch.state);
        scratch.state.set_legacy_clip(id, rect);
        rect
    }

    fn clip_axes_from_facts(&self, id: Piece, facts: u16) -> (bool, bool) {
        if !self.view.clips_overflow(id) {
            return (false, false);
        }
        if facts & FACT_STYLE_PRESENT == 0 {
            return (true, true);
        }
        let clip_x = facts & FACT_CLIPS_X != 0;
        let clip_y = facts & FACT_CLIPS_Y != 0;
        if !clip_x && !clip_y {
            (true, true)
        } else {
            (clip_x, clip_y)
        }
    }

    fn overflow_clip_axes(&mut self, id: Piece, state: &mut FragmentState) -> (bool, bool) {
        if !self.view.clips_overflow(id) {
            return (false, false);
        }
        let facts = self.style_facts(id, state);
        self.clip_axes_from_facts(id, facts)
    }

    pub(super) fn clips_both_axes(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        let (clip_x, clip_y) = self.overflow_clip_axes(id, state);
        clip_x && clip_y
    }

    pub(super) fn clips_both_axes_peek(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        if !self.view.clips_overflow(id) {
            return false;
        }
        let facts = self.peek_style_facts(id, state);
        let (clip_x, clip_y) = self.clip_axes_from_facts(id, facts);
        clip_x && clip_y
    }

    pub(super) fn clip_info_for(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> ClipInfo {
        if let Some(info) = scratch.state.clip_info(id) {
            return info;
        }
        let Some(padding_rect) = absolute_padding_rect(self.view, id, origin) else {
            let info = ClipInfo {
                rect: PhysicalRect::default(),
                radii: (self.clip_radii)(id),
            };
            scratch.state.set_clip_info(id, info);
            return info;
        };
        let overflow = if self.view.clips_overflow(id) {
            let rect = open_unclipped_axes(
                padding_rect,
                self.overflow_clip_axes(id, &mut scratch.state),
            );
            Some(ClipInfo {
                rect,
                radii: (self.clip_radii)(id),
            })
        } else {
            None
        };
        let legacy = self
            .legacy_clip_for(id, origin, scratch)
            .map(legacy_clip_info);
        let info = match (overflow, legacy) {
            (Some(overflow), Some(legacy)) => overflow.intersect(legacy),
            (Some(overflow), None) => overflow,
            (None, Some(legacy)) => legacy,
            (None, None) => ClipInfo {
                rect: padding_rect,
                radii: (self.clip_radii)(id),
            },
        };
        scratch.state.set_clip_info(id, info);
        info
    }

    pub(super) fn foreground_clip(
        &mut self,
        clip: Option<ClipInfo>,
        id: Piece,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> Option<ClipInfo> {
        if self.view.border_box(id).is_none() {
            return clip;
        }
        let clips_overflow = self.view.clips_overflow(id);
        let legacy = self.legacy_clip_for(id, origin, scratch);
        if !clips_overflow && legacy.is_none() {
            return clip;
        }
        let own = self.clip_info_for(id, origin, scratch);
        Some(match clip {
            Some(outer) => outer.intersect(own),
            None => own,
        })
    }

    pub(super) fn children_clip(
        &mut self,
        id: Piece,
        clips_overflow: bool,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        legacy_clip: Option<PhysicalRect>,
        scratch: &mut PlanScratch,
    ) -> Option<ClipInfo> {
        if !clips_overflow && legacy_clip.is_none() {
            return clip;
        }
        let own = self.clip_info_for(id, origin, scratch);
        Some(match clip {
            Some(outer) => outer.intersect(own),
            None => own,
        })
    }
}
