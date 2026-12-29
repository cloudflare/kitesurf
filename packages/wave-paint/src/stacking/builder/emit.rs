// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Emission of stacking contexts, buckets and pseudo-element groups into the plan.
use wave_layout::geometry::PhysicalPoint;
use wave_layout::view::Piece;

use crate::borders_shadows::CornerRadius;

use super::super::buckets::{entry_from_item, ContextBuckets, ContextItem};
use super::super::clip::{rect_is_empty, with_legacy_clip};
use super::super::plan::{ClipInfo, PaintEntry, PaintPhase, StackingPlan};
use super::super::scratch::{PlanScratch, NO_PSEUDO_GROUP};
use super::super::z_order::sort_z_index;
use super::{PendingFragment, PlanBuilder};

impl<'a> PlanBuilder<'a> {
    pub(in crate::stacking) fn emit_context(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        root_phase: PaintPhase,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let Some(facts) = self.view.facts(id) else {
            return;
        };
        let (in_fixed, transformed) = scratch
            .state
            .flags(id)
            .unwrap_or((facts.is_fixed_position, facts.transform.is_some()));
        let legacy_clip = self.legacy_clip_for(id, origin, scratch);
        if legacy_clip.is_some_and(rect_is_empty) {
            plan.culled_count += 1;
            return;
        }
        let entry_clip = with_legacy_clip(clip, legacy_clip);
        let visible = self.is_visible(id, facts, origin, transformed, &mut scratch.state);
        let z_index = self.view.z_index(id).unwrap_or(0);
        let outline_base = scratch.outline_entries.len();
        if visible && !self.skips_box_entry(id, root_phase, &mut scratch.state) {
            let entry = PaintEntry {
                piece: id,
                abs_origin: origin,
                clip_rect: entry_clip.map(|info| info.rect),
                clip_radii: entry_clip.map_or([CornerRadius::ZERO; 4], |info| info.radii),
                phase: root_phase,
                z_index,
                transformed,
            };
            let head = self.push_paint_entry(plan, entry, scratch);
            self.schedule_outline(&entry, head, scratch);
        } else if !visible {
            plan.culled_count += 1;
            if self.clips_both_axes(id, &mut scratch.state) {
                return;
            }
        }
        let mut buckets = scratch.take_buckets();
        let skips_contents = facts.skips_contents;
        if visible && !skips_contents && self.view.has_lines(id) {
            let fg_clip = self.foreground_clip(entry_clip, id, origin, scratch);
            buckets.foreground.push(ContextItem {
                id,
                origin,
                clip: fg_clip,
                z_index,
                phase: PaintPhase::ForegroundAndLines,
                is_stacking_context: false,
                pseudo_group: NO_PSEUDO_GROUP,
                visible: true,
                transformed,
            });
        }
        if let Some(first) = facts.first_child.filter(|_| !skips_contents) {
            let clips_overflow = facts.clips_overflow;
            let clip_ancestor = if clips_overflow {
                Some(id)
            } else {
                scratch.state.clip_parent(id)
            };
            let parent_clip =
                self.children_clip(id, clips_overflow, origin, clip, legacy_clip, scratch);
            let parent_scroll = self.child_scroll_offset(id, clips_overflow);
            let parent_is_flex_or_grid = self.is_flex_or_grid(id, &mut scratch.state);
            let template = PendingFragment {
                id: first,
                parent_id: id,
                parent_is_flex_or_grid,
                parent_origin: origin,
                parent_scroll,
                parent_clip,
                clip_ancestor,
                ancestor_in_fixed: in_fixed,
                ancestor_transformed: transformed,
                group: None,
                siblings_pushed: false,
            };
            scratch.pending.clear();
            self.push_children(plan, scratch, id, origin, template);
            self.collect_scope(&mut buckets, plan, scratch);
        }
        self.emit_buckets(buckets, plan, scratch, outline_base);
        self.flush_outlines(plan, scratch, outline_base);
    }

    fn emit_buckets(
        &mut self,
        mut buckets: ContextBuckets,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        outline_base: usize,
    ) {
        sort_z_index(&mut buckets.negative, &mut scratch.z_sort);
        self.emit_items(&mut buckets.negative, plan, scratch, outline_base);
        self.emit_items(&mut buckets.blocks, plan, scratch, outline_base);
        self.emit_items(&mut buckets.floats, plan, scratch, outline_base);
        self.emit_items(&mut buckets.foreground, plan, scratch, outline_base);
        self.emit_items(&mut buckets.zero, plan, scratch, outline_base);
        sort_z_index(&mut buckets.positive, &mut scratch.z_sort);
        self.emit_items(&mut buckets.positive, plan, scratch, outline_base);
        scratch.return_buckets(buckets);
    }

    fn emit_items(
        &mut self,
        items: &mut Vec<ContextItem>,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        outline_base: usize,
    ) {
        for item in items.iter().copied() {
            if item.is_stacking_context {
                self.emit_context(item.id, item.origin, item.clip, item.phase, plan, scratch);
            } else if item.pseudo_group != NO_PSEUDO_GROUP {
                self.emit_pseudo_context(item, plan, scratch, outline_base);
            } else {
                if !item.visible || self.skips_box_entry(item.id, item.phase, &mut scratch.state) {
                    continue;
                }
                let entry = entry_from_item(item);
                let head = self.push_paint_entry(plan, entry, scratch);
                self.schedule_outline(&entry, head, scratch);
            }
        }
        items.clear();
    }

    fn emit_pseudo_context(
        &mut self,
        item: ContextItem,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        outline_base: usize,
    ) {
        if item.visible && !self.skips_box_entry(item.id, item.phase, &mut scratch.state) {
            let entry = entry_from_item(item);
            let head = self.push_paint_entry(plan, entry, scratch);
            self.schedule_outline(&entry, head, scratch);
        }
        let group_index = item.pseudo_group as usize;
        let mut group = scratch.take_group(group_index);
        self.emit_items(&mut group.blocks, plan, scratch, outline_base);
        self.emit_items(&mut group.floats, plan, scratch, outline_base);
        self.emit_items(&mut group.foreground, plan, scratch, outline_base);
        scratch.return_group(group_index, group);
    }
}
