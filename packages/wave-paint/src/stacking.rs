// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.2 Appendix E stacking plan construction for fragment trees.

use std::cmp::Ordering;

use wave_layout::fragment::{Fragment, FragmentPayload, FragmentTree};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::{compute_sticky_offset, ScrollState};
use wave_layout::FragmentId;

/// Paint phase within one stacking context.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaintPhase {
    /// Stacking context root and in-flow non-positioned block content.
    BackgroundAndBorders,
    /// Non-positioned floats.
    Floats,
    /// In-flow inline and line-box foreground.
    ForegroundAndLines,
    /// Positioned descendants and z-indexed stacking contexts.
    Positioned,
}

/// One fragment scheduled in a stacking plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintEntry {
    pub fragment_id: FragmentId,
    pub abs_origin: PhysicalPoint,
    pub clip_rect: Option<PhysicalRect>,
    pub phase: PaintPhase,
    pub z_index: i32,
}

/// Ordered paint entries and culling count for a fragment tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StackingPlan {
    pub entries: Vec<PaintEntry>,
    pub culled_count: u32,
}

/// Build a stacking plan for `tree` clipped to `viewport_clip`.
pub fn build_stacking_plan(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
) -> StackingPlan {
    let Some(root) = tree.root() else {
        return StackingPlan::default();
    };
    let Some(root_fragment) = tree.get(root) else {
        return StackingPlan::default();
    };
    let sticky = sticky_offset_for(tree, root, root_fragment, scroll);
    let origin = PhysicalPoint {
        x: root_fragment.border_rect.x + sticky.x,
        y: root_fragment.border_rect.y + sticky.y,
    };
    let builder = PlanBuilder {
        tree,
        scroll,
        viewport_clip,
    };
    let mut plan = StackingPlan::default();
    let mut scratch = PlanScratch::default();
    builder.emit_context(
        root,
        origin,
        None,
        PaintPhase::BackgroundAndBorders,
        &mut plan,
        &mut scratch,
    );
    plan
}

const MAX_STACKING_SCRATCH_DEPTH: usize = 16;

#[derive(Clone, Copy)]
struct ContextItem {
    id: FragmentId,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
    z_index: i32,
    phase: PaintPhase,
    is_stacking_context: bool,
}

#[derive(Default)]
struct ContextBuckets {
    negative: Vec<ContextItem>,
    blocks: Vec<ContextItem>,
    floats: Vec<ContextItem>,
    foreground: Vec<ContextItem>,
    zero: Vec<ContextItem>,
    positive: Vec<ContextItem>,
}

impl ContextBuckets {
    fn clear(&mut self) {
        self.negative.clear();
        self.blocks.clear();
        self.floats.clear();
        self.foreground.clear();
        self.zero.clear();
        self.positive.clear();
    }
}

#[derive(Default)]
struct PlanScratch {
    pending: Vec<PendingFragment>,
    buckets: Vec<ContextBuckets>,
}

impl PlanScratch {
    fn take_buckets(&mut self) -> ContextBuckets {
        let mut buckets = self.buckets.pop().unwrap_or_default();
        buckets.clear();
        buckets
    }

    fn return_buckets(&mut self, buckets: ContextBuckets) {
        if self.buckets.len() < MAX_STACKING_SCRATCH_DEPTH {
            self.buckets.push(buckets);
        }
    }
}

#[derive(Clone, Copy)]
struct PendingFragment {
    id: FragmentId,
    parent_id: FragmentId,
    parent_origin: PhysicalPoint,
    parent_clip: Option<PhysicalRect>,
}

struct PlanBuilder<'a> {
    tree: &'a FragmentTree,
    scroll: &'a ScrollState,
    viewport_clip: PhysicalRect,
}

impl PlanBuilder<'_> {
    fn emit_context(
        &self,
        id: FragmentId,
        origin: PhysicalPoint,
        clip: Option<PhysicalRect>,
        root_phase: PaintPhase,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let Some(fragment) = self.tree.get(id) else {
            return;
        };
        if is_visible(self.tree, fragment, origin, self.viewport_clip) {
            plan.entries.push(PaintEntry {
                fragment_id: id,
                abs_origin: origin,
                clip_rect: clip,
                phase: root_phase,
                z_index: fragment.z_index(self.tree).unwrap_or(0),
            });
        } else {
            plan.culled_count += 1;
            if fragment.clips_overflow() {
                return;
            }
        }
        let mut buckets = scratch.take_buckets();
        let Some(first) = fragment.first_child else {
            scratch.return_buckets(buckets);
            return;
        };
        let pending = PendingFragment {
            id: first,
            parent_id: id,
            parent_origin: origin,
            parent_clip: clip,
        };
        self.collect_children(pending, plan, &mut buckets, &mut scratch.pending);
        self.emit_buckets(plan, buckets, scratch);
    }

    fn collect_children(
        &self,
        first: PendingFragment,
        plan: &mut StackingPlan,
        buckets: &mut ContextBuckets,
        pending_stack: &mut Vec<PendingFragment>,
    ) {
        pending_stack.clear();
        pending_stack.push(first);
        while let Some(pending) = pending_stack.pop() {
            let Some(child) = self.tree.get(pending.id) else {
                continue;
            };
            let (origin, clip) = self.child_state(&pending, child);
            if let Some(sibling) = child.next_sibling {
                pending_stack.push(PendingFragment {
                    id: sibling,
                    parent_id: pending.parent_id,
                    parent_origin: pending.parent_origin,
                    parent_clip: pending.parent_clip,
                });
            }
            if !self.process_child(pending.id, child, origin, clip, plan, buckets) {
                continue;
            }
            let Some(first_child) = child.first_child else {
                continue;
            };
            pending_stack.push(PendingFragment {
                id: first_child,
                parent_id: pending.id,
                parent_origin: origin,
                parent_clip: clip,
            });
        }
    }

    fn child_state(
        &self,
        pending: &PendingFragment,
        child: &Fragment,
    ) -> (PhysicalPoint, Option<PhysicalRect>) {
        let parent = self.tree.get(pending.parent_id);
        let clips = parent.is_some_and(|p| p.clips_overflow());
        let scroll_offset = if clips {
            self.scroll.get(pending.parent_id)
        } else {
            PhysicalPoint::default()
        };
        let sticky = sticky_offset_for(self.tree, pending.id, child, self.scroll);
        let origin = PhysicalPoint {
            x: pending.parent_origin.x + child.border_rect.x - scroll_offset.x + sticky.x,
            y: pending.parent_origin.y + child.border_rect.y - scroll_offset.y + sticky.y,
        };
        let clip = match parent {
            Some(p) if p.clips_overflow() => {
                let padding = absolute_padding_rect(self.tree, p, pending.parent_origin);
                Some(intersect_clip(pending.parent_clip, padding))
            }
            _ => pending.parent_clip,
        };
        (origin, clip)
    }

    fn process_child(
        &self,
        id: FragmentId,
        child: &Fragment,
        origin: PhysicalPoint,
        clip: Option<PhysicalRect>,
        plan: &mut StackingPlan,
        buckets: &mut ContextBuckets,
    ) -> bool {
        let z_index = child.z_index(self.tree);
        if child.is_stacking_context() || z_index.is_some() {
            let z = z_index.unwrap_or(0);
            let item = ContextItem {
                id,
                origin,
                clip,
                z_index: z,
                phase: stacking_context_phase(self.tree, child),
                is_stacking_context: true,
            };
            push_stacking_item(buckets, z, item);
            return false;
        }
        if !is_visible(self.tree, child, origin, self.viewport_clip) {
            plan.culled_count += 1;
            return !child.clips_overflow();
        }
        let item = ContextItem {
            id,
            origin,
            clip,
            z_index: z_index.unwrap_or(0),
            phase: non_stacking_phase(child),
            is_stacking_context: false,
        };
        push_non_stacking_item(buckets, item);
        true
    }

    fn emit_buckets(
        &self,
        plan: &mut StackingPlan,
        mut buckets: ContextBuckets,
        scratch: &mut PlanScratch,
    ) {
        buckets.negative.sort_by_key(|item| item.z_index);
        self.emit_items(plan, &mut buckets.negative, scratch);
        self.emit_items(plan, &mut buckets.blocks, scratch);
        self.emit_items(plan, &mut buckets.floats, scratch);
        self.emit_items(plan, &mut buckets.foreground, scratch);
        self.emit_items(plan, &mut buckets.zero, scratch);
        buckets.positive.sort_by_key(|item| item.z_index);
        self.emit_items(plan, &mut buckets.positive, scratch);
        scratch.return_buckets(buckets);
    }

    fn emit_items(
        &self,
        plan: &mut StackingPlan,
        items: &mut Vec<ContextItem>,
        scratch: &mut PlanScratch,
    ) {
        for item in items.iter().copied() {
            if item.is_stacking_context {
                self.emit_context(item.id, item.origin, item.clip, item.phase, plan, scratch);
            } else {
                plan.entries.push(PaintEntry {
                    fragment_id: item.id,
                    abs_origin: item.origin,
                    clip_rect: item.clip,
                    phase: item.phase,
                    z_index: item.z_index,
                });
            }
        }
        items.clear();
    }
}

fn push_stacking_item(buckets: &mut ContextBuckets, z_index: i32, item: ContextItem) {
    match z_index.cmp(&0) {
        Ordering::Less => buckets.negative.push(item),
        Ordering::Equal => buckets.zero.push(item),
        Ordering::Greater => buckets.positive.push(item),
    }
}

fn push_non_stacking_item(buckets: &mut ContextBuckets, item: ContextItem) {
    match item.phase {
        PaintPhase::BackgroundAndBorders => buckets.blocks.push(item),
        PaintPhase::Floats => buckets.floats.push(item),
        PaintPhase::ForegroundAndLines => buckets.foreground.push(item),
        PaintPhase::Positioned => buckets.zero.push(item),
    }
}

fn stacking_context_phase(tree: &FragmentTree, fragment: &Fragment) -> PaintPhase {
    if fragment.is_positioned() || fragment.z_index(tree).is_some() {
        PaintPhase::Positioned
    } else {
        PaintPhase::BackgroundAndBorders
    }
}

fn non_stacking_phase(fragment: &Fragment) -> PaintPhase {
    if fragment.is_positioned() {
        PaintPhase::Positioned
    } else if fragment.is_float() {
        PaintPhase::Floats
    } else if matches!(fragment.payload(), FragmentPayload::LineRange { .. }) {
        PaintPhase::ForegroundAndLines
    } else {
        PaintPhase::BackgroundAndBorders
    }
}

fn sticky_offset_for(
    tree: &FragmentTree,
    id: FragmentId,
    fragment: &Fragment,
    scroll: &ScrollState,
) -> PhysicalPoint {
    if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
        compute_sticky_offset(tree, id, scroll)
    } else {
        PhysicalPoint::default()
    }
}

fn is_visible(
    tree: &FragmentTree,
    fragment: &Fragment,
    origin: PhysicalPoint,
    viewport: PhysicalRect,
) -> bool {
    rects_intersect(absolute_ink_rect(tree, fragment, origin), viewport)
}

fn absolute_ink_rect(
    tree: &FragmentTree,
    fragment: &Fragment,
    origin: PhysicalPoint,
) -> PhysicalRect {
    let ink = fragment.ink_overflow(tree);
    if ink.width <= 0.0 || ink.height <= 0.0 {
        return PhysicalRect {
            x: origin.x,
            y: origin.y,
            width: fragment.border_rect.width,
            height: fragment.border_rect.height,
        };
    }
    let (dx, dy) = if ink == fragment.border_rect {
        (0.0, 0.0)
    } else {
        (ink.x, ink.y)
    };
    PhysicalRect {
        x: origin.x + dx,
        y: origin.y + dy,
        width: ink.width,
        height: ink.height,
    }
}

fn absolute_padding_rect(
    tree: &FragmentTree,
    fragment: &Fragment,
    origin: PhysicalPoint,
) -> PhysicalRect {
    let padding = fragment.padding_rect(tree);
    PhysicalRect {
        x: origin.x + padding.x - fragment.border_rect.x,
        y: origin.y + padding.y - fragment.border_rect.y,
        width: padding.width,
        height: padding.height,
    }
}

fn intersect_clip(outer: Option<PhysicalRect>, inner: PhysicalRect) -> PhysicalRect {
    outer.map_or(inner, |outer| intersect_rect(outer, inner))
}

fn intersect_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

fn rects_intersect(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

#[cfg(test)]
mod tests {
    use super::{build_stacking_plan, PaintPhase, StackingPlan};
    use wave_layout::fragment::{Fragment, FragmentInit, FragmentTree};
    use wave_layout::geometry::PhysicalRect;
    use wave_layout::query::ScrollState;
    use wave_layout::{BoxId, FragmentId};

    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }

    fn fragment(border_rect: PhysicalRect) -> FragmentInit {
        FragmentInit::new(BoxId::from_index(0).expect("box id"), None, border_rect)
    }

    fn add(tree: &mut FragmentTree, r: PhysicalRect) -> FragmentId {
        tree.alloc_fragment(fragment(r))
    }

    fn edit(tree: &mut FragmentTree, id: FragmentId) -> &mut Fragment {
        tree.get_mut(id).expect("fragment")
    }

    fn child(tree: &mut FragmentTree, parent: FragmentId, r: PhysicalRect) -> FragmentId {
        let id = add(tree, r);
        tree.append_child(parent, id);
        id
    }

    fn stacking_child(
        tree: &mut FragmentTree,
        parent: FragmentId,
        r: PhysicalRect,
        z_index: i32,
    ) -> FragmentId {
        let id = child(tree, parent, r);
        tree.set_z_index(id, Some(z_index));
        edit(tree, id).set_stacking_context(true);
        edit(tree, id).set_positioned(true);
        id
    }

    fn viewport() -> PhysicalRect {
        rect(0.0, 0.0, 200.0, 200.0)
    }

    fn ids(plan: &StackingPlan) -> Vec<FragmentId> {
        plan.entries.iter().map(|entry| entry.fragment_id).collect()
    }

    #[test]
    fn appendix_e_order_visits_stacking_buckets_in_sequence() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 500.0, 500.0));
        tree.set_root(root);
        let negative = stacking_child(&mut tree, root, rect(10.0, 10.0, 20.0, 20.0), -2);
        let block = child(&mut tree, root, rect(0.0, 0.0, 50.0, 50.0));
        let float = child(&mut tree, root, rect(60.0, 0.0, 30.0, 30.0));
        edit(&mut tree, float).set_float(true);
        let positioned = child(&mut tree, root, rect(0.0, 80.0, 40.0, 40.0));
        edit(&mut tree, positioned).set_positioned(true);
        let positive = stacking_child(&mut tree, root, rect(90.0, 0.0, 25.0, 25.0), 3);
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(
            ids(&plan),
            vec![root, negative, block, float, positioned, positive]
        );
        let phases: Vec<_> = plan.entries.iter().map(|entry| entry.phase).collect();
        assert_eq!(
            phases,
            vec![
                PaintPhase::BackgroundAndBorders,
                PaintPhase::Positioned,
                PaintPhase::BackgroundAndBorders,
                PaintPhase::Floats,
                PaintPhase::Positioned,
                PaintPhase::Positioned,
            ]
        );
        let z_indexes: Vec<_> = plan.entries.iter().map(|entry| entry.z_index).collect();
        assert_eq!(z_indexes, vec![0, -2, 0, 0, 0, 3]);
    }

    #[test]
    fn equal_z_index_preserves_tree_order() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 500.0, 500.0));
        tree.set_root(root);
        let neg_first = stacking_child(&mut tree, root, rect(0.0, 0.0, 10.0, 10.0), -1);
        let neg_second = stacking_child(&mut tree, root, rect(10.0, 0.0, 10.0, 10.0), -1);
        let pos_first = stacking_child(&mut tree, root, rect(20.0, 0.0, 10.0, 10.0), 4);
        let pos_second = stacking_child(&mut tree, root, rect(30.0, 0.0, 10.0, 10.0), 4);
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(
            ids(&plan),
            vec![root, neg_first, neg_second, pos_first, pos_second]
        );
    }

    #[test]
    fn hoisted_positive_child_keeps_ancestor_overflow_clip() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
        tree.set_root(root);
        let clipper = child(&mut tree, root, rect(20.0, 30.0, 100.0, 80.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        let hoisted = stacking_child(&mut tree, clipper, rect(5.0, 5.0, 50.0, 50.0), 2);
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, clipper, hoisted]);
        let entry = plan
            .entries
            .iter()
            .find(|entry| entry.fragment_id == hoisted)
            .expect("hoisted entry");
        assert_eq!(entry.clip_rect, Some(rect(20.0, 30.0, 100.0, 80.0)));
        assert_eq!(entry.abs_origin.x, 25.0);
        assert_eq!(entry.abs_origin.y, 35.0);
    }

    #[test]
    fn culling_skips_offscreen_clipped_and_keeps_unclipped_overflow() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let clipped = child(&mut tree, root, rect(300.0, 0.0, 50.0, 50.0));
        edit(&mut tree, clipped).set_clips_overflow(true);
        let _hidden = child(&mut tree, clipped, rect(0.0, 0.0, 20.0, 20.0));
        let unclipped = child(&mut tree, root, rect(300.0, 100.0, 50.0, 50.0));
        let overflowing = child(&mut tree, unclipped, rect(-290.0, 0.0, 30.0, 30.0));
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, overflowing]);
        assert_eq!(plan.culled_count, 2);
    }
}
