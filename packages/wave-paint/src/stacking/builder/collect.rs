// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Child collection: pushing pending fragments, culling and scope collection.
use style::values::computed::Display;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{Piece, PieceFacts};
use wave_layout::BoxId;

use crate::{border_image, effects_replaced, style_extract};

use super::super::buckets::{push_stacking_item, ContextBuckets, ContextItem};
use super::super::clip::{rect_is_empty, with_legacy_clip};
use super::super::fragments::ClipIndex;
use super::super::plan::{PaintPhase, StackingPlan};
use super::super::scratch::{PlanScratch, CHILD_BAND_SLACK, NO_PSEUDO_GROUP};
use super::super::stylo::{compute_style_facts, FACT_ATOMIC_INLINE, FACT_REACHES_OUT};
use super::{PendingFragment, PlanBuilder};

impl<'a> PlanBuilder<'a> {
    pub(super) fn push_children(
        &mut self,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        parent_id: Piece,
        parent_origin: PhysicalPoint,
        template: PendingFragment,
    ) {
        let Some(first) = self
            .view
            .facts(parent_id)
            .and_then(|facts| facts.first_child)
        else {
            return;
        };
        // Spans are relative to the parent's layout y; its scroll shifts the painted children.
        let top =
            self.viewport_clip.y - parent_origin.y + template.parent_scroll.y - CHILD_BAND_SLACK;
        let bottom = top + self.viewport_clip.height + CHILD_BAND_SLACK * 2.0;
        let empty_box = self.empty_column_box(parent_id, first);
        let index = self.cache.as_mut().and_then(|cache| cache.index.take());
        if let Some(index) = index {
            let visited = if let Some(parent) = index.parents.get(&parent_id) {
                parent.visit_rev(top, bottom, |id| {
                    self.queue_child(template, id, plan, scratch);
                });
                true
            } else {
                false
            };
            if let Some(cache) = self.cache.as_mut() {
                cache.index = Some(index);
            }
            if visited {
                return;
            }
        }
        if let Some(index) = self.view.child_spans(parent_id) {
            let view = self.view;
            index.visit_rev(top, bottom, |id| {
                let piece = view.piece(id);
                if empty_box.is_none_or(|empty| view.box_id(piece) != Some(empty)) {
                    self.queue_child(template, piece, plan, scratch);
                }
            });
            return;
        }
        let mut item = template;
        item.id = first;
        item.siblings_pushed = false;
        scratch.pending.push(item);
    }

    /// The box of a column fragment that paints nothing, decided once for the whole box.
    fn empty_column_box(&self, parent: Piece, first: Piece) -> Option<BoxId> {
        self.view.column_info(parent)?;
        let facts = self.view.facts(first)?;
        if facts.is_stacking_context
            || facts.is_positioned
            || facts.is_float
            || facts.clips_overflow
            || facts.transform.is_some()
            || facts.skips_contents
            || facts.first_child.is_some()
            || self.view.has_lines(first)
            || self.view.field_text(first).is_some()
            || self.view.content_image_url(first).is_some()
        {
            return None;
        }
        let node = self.view.node(first)?;
        let styles = self.styles?;
        let links = styles.doc.links(node);
        if styles.doc.element(node)?.replaced().is_some()
            || styles.doc.default_form_control_state(node).is_some()
            || links.and_then(|l| l.first_child()).is_some()
        {
            return None;
        }
        let plain = styles.with_style(self.view, first, |cv| {
            let border = style_extract::computed_border_widths(cv);
            let spec =
                style_extract::extract_effect_spec_with_border_rect(cv, styles.doc, facts.border);
            let bits = compute_style_facts(cv, false, false);
            let ok = [
                !style_extract::has_background(cv) && bits & FACT_REACHES_OUT == 0,
                style_extract::extract_column_rule(cv).is_none(),
                !border_image::has_border_image_source(cv) && !effects_replaced::has_mask_image(cv),
                border.top + border.right + border.bottom + border.left <= 0.0,
                spec.clip_path.is_none() && spec.backdrop_filters.is_empty(),
                spec.opacity >= 1.0,
                spec.blend_mode == crate::BlendModeKind::Normal && !spec.isolation,
                spec.border_radii.iter().all(|r| *r <= 0.0),
                matches!(*cv.get_box().get_display(), Display::Block),
            ];
            ok.iter().all(|v| *v)
        });
        let box_id = self.view.box_id(first)?;
        (plain == Some(true)).then_some(box_id)
    }

    fn queue_child(
        &mut self,
        template: PendingFragment,
        id: Piece,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let Some(facts) = self.view.facts(id) else {
            return;
        };
        if self.pre_cull_child(&template, id, facts, scratch) {
            plan.culled_count += 1;
            return;
        }
        let mut item = template;
        item.id = id;
        item.siblings_pushed = true;
        scratch.pending.push(item);
    }

    /// The early cull of collect_scope, applied before the fragment enters the pending stack.
    fn pre_cull_child(
        &mut self,
        pending: &PendingFragment,
        child: Piece,
        facts: PieceFacts,
        scratch: &mut PlanScratch,
    ) -> bool {
        if facts.is_stacking_context {
            return false;
        }
        let (origin, _, own_transformed) = self.child_state(pending, child, facts);
        let transformed = pending.ancestor_transformed || own_transformed;
        let visible = transformed
            || match self.visible_rect(child, facts, origin) {
                Some(rect) => {
                    if self.rect_may_paint(child, facts, rect, rect) {
                        true
                    } else {
                        let bits = self.peek_style_facts(child, &mut scratch.state);
                        bits & FACT_REACHES_OUT != 0
                            || self.outline_reaches(child, bits, facts, origin, rect)
                    }
                }
                None => false,
            };
        let has_children = !facts.skips_contents && facts.first_child.is_some();
        if !visible && (!has_children || self.clips_both_axes_peek(child, &mut scratch.state)) {
            return true;
        }
        let legacy_clip = self.legacy_clip_for(child, origin, scratch);
        legacy_clip.is_some_and(rect_is_empty)
    }

    /// Whether the stored subtree band of `child` at `origin_y` misses the viewport band.
    fn band_misses_view(&self, child: Piece, origin_y: f32) -> bool {
        let Some((top, bottom)) = self
            .cache
            .as_deref()
            .and_then(|cache| cache.index.as_ref())
            .and_then(|index| index.subtree_band(child))
        else {
            return false;
        };
        let view_top = self.viewport_clip.y - CHILD_BAND_SLACK;
        let view_bottom = self.viewport_clip.y + self.viewport_clip.height + CHILD_BAND_SLACK;
        origin_y + bottom < view_top || origin_y + top > view_bottom
    }

    pub(super) fn collect_scope(
        &mut self,
        main: &mut ContextBuckets,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        while let Some(pending) = scratch.pending.pop() {
            let child = pending.id;
            let Some(facts) = self.view.facts(child) else {
                continue;
            };
            if !pending.siblings_pushed {
                if let Some(sibling) = facts.next_sibling {
                    scratch.pending.push(PendingFragment {
                        id: sibling,
                        parent_id: pending.parent_id,
                        parent_is_flex_or_grid: pending.parent_is_flex_or_grid,
                        parent_origin: pending.parent_origin,
                        parent_scroll: pending.parent_scroll,
                        parent_clip: pending.parent_clip,
                        clip_ancestor: pending.clip_ancestor,
                        ancestor_in_fixed: pending.ancestor_in_fixed,
                        ancestor_transformed: pending.ancestor_transformed,
                        group: pending.group,
                        siblings_pushed: false,
                    });
                }
            }
            let (origin, clip, own_transformed) = self.child_state(&pending, child, facts);
            if self.band_misses_view(child, origin.y) {
                plan.culled_count += 1;
                continue;
            }
            let transformed = pending.ancestor_transformed || own_transformed;
            let in_fixed = pending.ancestor_in_fixed || facts.is_fixed_position;
            let skips_contents = facts.skips_contents;
            let has_children = !skips_contents && facts.first_child.is_some();
            if facts.is_stacking_context {
                let legacy_clip = self.legacy_clip_for(child, origin, scratch);
                if legacy_clip.is_some_and(rect_is_empty) {
                    plan.culled_count += 1;
                    continue;
                }
                self.record_fragment(
                    child,
                    origin,
                    pending.clip_ancestor,
                    in_fixed,
                    transformed,
                    scratch,
                );
                let z_index = self.view.z_index(child);
                let z = z_index.unwrap_or(0);
                let phase = if facts.is_positioned || z_index.is_some() {
                    PaintPhase::Positioned
                } else {
                    PaintPhase::BackgroundAndBorders
                };
                let item = ContextItem {
                    id: child,
                    origin,
                    clip,
                    z_index: z,
                    phase,
                    is_stacking_context: true,
                    pseudo_group: NO_PSEUDO_GROUP,
                    visible: true,
                    transformed,
                };
                push_stacking_item(main, z, item);
                continue;
            }
            let visible = self.is_visible(child, facts, origin, transformed, &mut scratch.state);
            if !visible {
                if !has_children || self.clips_both_axes(child, &mut scratch.state) {
                    plan.culled_count += 1;
                    continue;
                }
            }
            let legacy_clip = self.legacy_clip_for(child, origin, scratch);
            if legacy_clip.is_some_and(rect_is_empty) {
                plan.culled_count += 1;
                continue;
            }
            self.record_fragment(
                child,
                origin,
                pending.clip_ancestor,
                in_fixed,
                transformed,
                scratch,
            );
            let clip = with_legacy_clip(&mut scratch.state, clip, legacy_clip);
            if !visible {
                plan.culled_count += 1;
            }
            let clips_overflow = facts.clips_overflow;
            let child_clip_ancestor = if clips_overflow {
                Some(child)
            } else {
                pending.clip_ancestor
            };
            if facts.is_positioned || facts.is_float {
                self.collect_pseudo_child(
                    child,
                    origin,
                    clip,
                    legacy_clip,
                    visible,
                    in_fixed,
                    transformed,
                    pending.group,
                    child_clip_ancestor,
                    main,
                    plan,
                    scratch,
                );
                continue;
            }
            let parent_is_flex_or_grid = pending.parent_is_flex_or_grid;
            let inline_like = facts.is_inline_level || parent_is_flex_or_grid;
            let atomic = inline_like
                && (parent_is_flex_or_grid
                    || self.style_facts(child, &mut scratch.state) & FACT_ATOMIC_INLINE != 0);
            let background = ContextItem {
                id: child,
                origin,
                clip,
                z_index: 0,
                phase: PaintPhase::BackgroundAndBorders,
                is_stacking_context: false,
                pseudo_group: NO_PSEUDO_GROUP,
                visible,
                transformed,
            };
            let lines = if visible && !skips_contents && self.view.has_lines(child) {
                let fg_clip = self.foreground_clip(clip, child, origin, scratch);
                Some(ContextItem {
                    id: child,
                    origin,
                    clip: fg_clip,
                    z_index: 0,
                    phase: PaintPhase::ForegroundAndLines,
                    is_stacking_context: false,
                    pseudo_group: NO_PSEUDO_GROUP,
                    visible: true,
                    transformed,
                })
            } else {
                None
            };
            let child_group = if atomic && (visible || has_children) {
                let needs_group = has_children || lines.is_some();
                let group_index = needs_group.then(|| scratch.alloc_group());
                if visible || group_index.is_some() {
                    let mut item = background;
                    if let Some(index) = group_index {
                        item.pseudo_group = index as u32;
                    }
                    let bucket = scratch.group_bucket(pending.group, main);
                    bucket.foreground.push(item);
                }
                if let (Some(index), Some(lines)) = (group_index, lines) {
                    if let Some(bucket) = scratch.groups.get_mut(index) {
                        bucket.foreground.push(lines);
                    }
                }
                group_index.or(pending.group)
            } else {
                if visible {
                    self.push_local_item(
                        main,
                        scratch,
                        pending.group,
                        facts.is_inline_level,
                        background,
                        lines,
                    );
                }
                pending.group
            };
            if let Some(first_child) = facts.first_child.filter(|_| !skips_contents) {
                let child_clip =
                    self.children_clip(child, clips_overflow, origin, clip, legacy_clip, scratch);
                let child_scroll = self.child_scroll_offset(child, clips_overflow);
                let child_is_flex_or_grid = self.is_flex_or_grid(child, &mut scratch.state);
                let template = PendingFragment {
                    id: first_child,
                    parent_id: child,
                    parent_is_flex_or_grid: child_is_flex_or_grid,
                    parent_origin: origin,
                    parent_scroll: child_scroll,
                    parent_clip: child_clip,
                    clip_ancestor: child_clip_ancestor,
                    ancestor_in_fixed: in_fixed,
                    ancestor_transformed: transformed,
                    group: child_group,
                    siblings_pushed: false,
                };
                self.push_children(plan, scratch, child, origin, template);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_pseudo_child(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        clip: ClipIndex,
        legacy_clip: Option<PhysicalRect>,
        visible: bool,
        in_fixed: bool,
        transformed: bool,
        parent_group: Option<usize>,
        clip_ancestor: Option<Piece>,
        main: &mut ContextBuckets,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let skips_contents = self.view.skips_contents(id);
        let has_children = !skips_contents && self.view.has_children(id);
        let needs_group = has_children || (visible && !skips_contents && self.has_lines(id));
        let group_index = if needs_group {
            Some(scratch.alloc_group())
        } else {
            None
        };
        let positioned = self.view.is_positioned(id);
        if visible || group_index.is_some() {
            let phase = if positioned {
                PaintPhase::Positioned
            } else {
                PaintPhase::Floats
            };
            let item = ContextItem {
                id,
                origin,
                clip,
                z_index: 0,
                phase,
                is_stacking_context: false,
                pseudo_group: group_index.map_or(NO_PSEUDO_GROUP, |index| index as u32),
                visible,
                transformed,
            };
            if positioned {
                main.zero.push(item);
            } else if let Some(group) = parent_group {
                if let Some(bucket) = scratch.groups.get_mut(group) {
                    bucket.floats.push(item);
                }
            } else {
                main.floats.push(item);
            }
        }
        let Some(group_index) = group_index else {
            return;
        };
        if visible && !skips_contents && self.has_lines(id) {
            let fg_clip = self.foreground_clip(clip, id, origin, scratch);
            if let Some(bucket) = scratch.groups.get_mut(group_index) {
                bucket.foreground.push(ContextItem {
                    id,
                    origin,
                    clip: fg_clip,
                    z_index: 0,
                    phase: PaintPhase::ForegroundAndLines,
                    is_stacking_context: false,
                    pseudo_group: NO_PSEUDO_GROUP,
                    visible: true,
                    transformed,
                });
            }
        }
        if let Some(first_child) = self.view.children(id).next().filter(|_| !skips_contents) {
            let clips_overflow = self.view.clips_overflow(id);
            let child_clip =
                self.children_clip(id, clips_overflow, origin, clip, legacy_clip, scratch);
            let child_scroll = self.child_scroll_offset(id, clips_overflow);
            let child_is_flex_or_grid = self.is_flex_or_grid(id, &mut scratch.state);
            let template = PendingFragment {
                id: first_child,
                parent_id: id,
                parent_is_flex_or_grid: child_is_flex_or_grid,
                parent_origin: origin,
                parent_scroll: child_scroll,
                parent_clip: child_clip,
                clip_ancestor,
                ancestor_in_fixed: in_fixed,
                ancestor_transformed: transformed,
                group: Some(group_index),
                siblings_pushed: false,
            };
            self.push_children(plan, scratch, id, origin, template);
        }
    }

    fn push_local_item(
        &self,
        main: &mut ContextBuckets,
        scratch: &mut PlanScratch,
        group: Option<usize>,
        inline_level: bool,
        background: ContextItem,
        lines: Option<ContextItem>,
    ) {
        let bucket = scratch.group_bucket(group, main);
        if inline_level {
            bucket.foreground.push(background);
        } else {
            bucket.blocks.push(background);
        }
        if let Some(lines) = lines {
            bucket.foreground.push(lines);
        }
    }
}
