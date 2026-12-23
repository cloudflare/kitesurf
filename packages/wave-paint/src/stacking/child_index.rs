// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for cutting the stacking walk by page band.
use rustc_hash::FxHashMap;
use wave_layout::fragment::{Fragment, FragmentPayload, FragmentTree};
use wave_layout::query::ScrollState;
use wave_layout::FragmentId;
use crate::box_styles::BoxStyles;
use super::{
    compute_style_facts, dense_slot, PlanStyleCache, StyleCacheEntry, StyleKey, FACT_REACHES_OUT,
};

const INDEX_CHILD_THRESHOLD: usize = 4;
pub(super) struct ParentIndex {
    pub(super) spans: Vec<(FragmentId, f32, f32)>,
    prefix_max_bottom: Vec<f32>,
    suffix_min_top: Vec<f32>,
}
impl ParentIndex {
    fn new(spans: Vec<(FragmentId, f32, f32)>) -> Self {
        let mut prefix = Vec::with_capacity(spans.len());
        let mut max_bottom = f32::NEG_INFINITY;
        for span in &spans {
            max_bottom = max_bottom.max(span.2);
            prefix.push(max_bottom);
        }
        let mut suffix = vec![f32::INFINITY; spans.len()];
        let mut min_top = f32::INFINITY;
        for (slot, span) in spans.iter().enumerate().rev() {
            min_top = min_top.min(span.1);
            suffix[slot] = min_top;
        }
        Self {
            spans,
            prefix_max_bottom: prefix,
            suffix_min_top: suffix,
        }
    }

    pub(super) fn range(&self, top: f32, bottom: f32) -> Option<(usize, usize)> {
        let lo = self.prefix_max_bottom.partition_point(|&v| v < top);
        let hi = self.suffix_min_top.partition_point(|&v| v <= bottom);
        (lo < hi).then_some((lo, hi - 1))
    }
}
#[derive(Default)]
pub(super) struct ChildIndex {
    pub(super) parents: FxHashMap<FragmentId, ParentIndex>,
}

struct Walk<'a> {
    tree: &'a FragmentTree,
    styles: Option<BoxStyles<'a>>,
    scroll: &'a ScrollState,
    cache: &'a mut PlanStyleCache,
}

impl ChildIndex {
    pub(super) fn build(
        tree: &FragmentTree,
        styles: Option<BoxStyles<'_>>,
        scroll: &ScrollState,
        cache: &mut PlanStyleCache,
    ) -> Self {
        let mut index = Self::default();
        let Some(root) = tree.root() else {
            return index;
        };
        let mut walk = Walk {
            tree,
            styles,
            scroll,
            cache,
        };
        let root_y = tree.get(root).map_or(0.0, |f| f.border_rect.y);
        let Some(first) = Frame::new(&mut walk, root, root_y, false) else {
            return index;
        };
        let mut stack = vec![first];
        loop {
            let next = stack.last_mut().and_then(|top| {
                let child = top.next?;
                top.next = walk.tree.get(child).and_then(|f| f.next_sibling);
                let y = top.y + walk.tree.get(child).map_or(0.0, |f| f.border_rect.y);
                Some((child, y, top.transformed))
            });
            if let Some((child, y, transformed)) = next {
                if let Some(frame) = Frame::new(&mut walk, child, y, transformed) {
                    stack.push(frame);
                }
                continue;
            }
            let Some(frame) = stack.pop() else { break };
            if let Some(parent) = stack.last_mut() {
                parent.spans.push((
                    frame.id,
                    frame.top - parent.y - parent.child_scroll,
                    frame.bottom - parent.y - parent.child_scroll,
                ));
                parent.top = parent.top.min(frame.top);
                parent.bottom = parent.bottom.max(frame.bottom);
            }
            if frame.spans.len() >= INDEX_CHILD_THRESHOLD {
                index
                    .parents
                    .insert(frame.id, ParentIndex::new(frame.spans));
            }
        }
        index
    }
}

struct Frame {
    id: FragmentId,
    y: f32,
    child_scroll: f32,
    transformed: bool,
    top: f32,
    bottom: f32,
    spans: Vec<(FragmentId, f32, f32)>,
    next: Option<FragmentId>,
}

impl Frame {
    fn new(walk: &mut Walk, id: FragmentId, y: f32, ancestor_transformed: bool) -> Option<Self> {
        let fragment = walk.tree.get(id)?;
        let transformed = ancestor_transformed || walk.tree.transform(id).is_some();
        let moving = transformed
            || fragment.is_fixed_position()
            || matches!(fragment.payload(), FragmentPayload::Sticky(_));
        let reach = facts(walk, id, fragment).is_some_and(|f| f & FACT_REACHES_OUT != 0);
        let ink = fragment.ink_overflow(walk.tree);
        let (dy, height) = if ink.width <= 0.0 || ink.height <= 0.0 {
            (0.0, fragment.border_rect.height)
        } else if ink == fragment.border_rect {
            (0.0, ink.height)
        } else {
            (ink.y, ink.height)
        };
        let unbounded = moving || reach || !dy.is_finite() || !height.is_finite();
        let (top, bottom) = if unbounded {
            (f32::NEG_INFINITY, f32::INFINITY)
        } else {
            (y + dy, y + dy + height)
        };
        let child_scroll = if fragment.clips_overflow() && Some(id) != walk.tree.root() {
            walk.scroll.get(id).y
        } else {
            0.0
        };
        Some(Self {
            id,
            y,
            child_scroll,
            transformed,
            top,
            bottom,
            spans: Vec::new(),
            next: fragment.first_child,
        })
    }
}

fn facts(walk: &mut Walk, id: FragmentId, fragment: &Fragment) -> Option<u16> {
    let styles = walk.styles?;
    let (positioned, clips_overflow) = (fragment.is_positioned(), fragment.clips_overflow());
    match fragment.node_id {
        Some(node) => styles.doc.with_computed_style(node, |cv| {
            let key = StyleKey::element(cv, positioned, clips_overflow);
            cached(walk.cache, id, key, || {
                compute_style_facts(cv, positioned, clips_overflow)
            })
        }),
        None => styles.pseudo(walk.tree, fragment).map(|pseudo| {
            let key = StyleKey::pseudo(fragment.box_id, pseudo.origin, positioned, clips_overflow);
            cached(walk.cache, id, key, || {
                compute_style_facts(&pseudo.style, positioned, clips_overflow)
            })
        }),
    }
}

fn cached(
    cache: &mut PlanStyleCache,
    id: FragmentId,
    key: StyleKey,
    compute: impl FnOnce() -> u16,
) -> u16 {
    let slot = dense_slot(&mut cache.entries, id.index() as usize);
    if slot.key == key && key != StyleKey::default() {
        return slot.facts;
    }
    let facts = compute();
    *slot = StyleCacheEntry { key, facts };
    facts
}
