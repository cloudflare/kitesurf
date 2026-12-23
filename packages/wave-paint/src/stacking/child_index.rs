// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for cutting the stacking walk by viewport.
use rustc_hash::FxHashMap;
use wave_layout::query::ScrollState;
use wave_layout::view::{LayoutView, Piece, Rounded, StyleOwner};
use crate::box_styles::BoxStyles;
use super::{
    compute_style_facts, dense_slot, PlanStyleCache, StyleCacheEntry, StyleKey, FACT_REACHES_OUT,
};

const INDEX_CHILD_THRESHOLD: usize = 4;
pub(super) struct ParentIndex {
    pub(super) spans: Vec<(Piece, f32, f32)>,
    prefix_max_bottom: Vec<f32>,
    suffix_min_top: Vec<f32>,
}
impl ParentIndex {
    fn new(spans: Vec<(Piece, f32, f32)>) -> Self {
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
    pub(super) parents: FxHashMap<Piece, ParentIndex>,
}
struct Walk<'a> {
    view: LayoutView<'a>,
    styles: Option<BoxStyles<'a>>,
    scroll: &'a ScrollState,
    cache: &'a mut PlanStyleCache,
}
impl ChildIndex {
    pub(super) fn build(
        view: LayoutView,
        styles: Option<BoxStyles<'_>>,
        scroll: &ScrollState,
        cache: &mut PlanStyleCache,
    ) -> Self {
        let mut index = Self::default();
        let Some(root) = view.root_piece() else {
            return index;
        };
        let mut walk = Walk {
            view,
            styles,
            scroll,
            cache,
        };
        let root_y = view.border_box(root).map_or(0.0, |Rounded(b)| b.y);
        let Some(first) = Frame::new(&mut walk, root, root_y, false) else {
            return index;
        };
        let mut stack = vec![first];
        loop {
            let next = stack.last_mut().and_then(|top| {
                let child = top.next?;
                top.next = walk.view.next_sibling(child);
                let y = top.y + walk.view.border_box(child).map_or(0.0, |Rounded(b)| b.y);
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
    id: Piece,
    y: f32,
    child_scroll: f32,
    transformed: bool,
    top: f32,
    bottom: f32,
    spans: Vec<(Piece, f32, f32)>,
    next: Option<Piece>,
}
impl Frame {
    fn new(walk: &mut Walk, id: Piece, y: f32, ancestor_transformed: bool) -> Option<Self> {
        let facts = walk.view.facts(id)?;
        let transformed = ancestor_transformed || facts.transform.is_some();
        let moving = transformed || facts.is_fixed_position || facts.is_sticky;
        let reach = style_facts(walk, id).is_some_and(|f| f & FACT_REACHES_OUT != 0);
        let Rounded(border) = walk.view.border_box(id)?;
        let ink = walk.view.ink_overflow(id)?;
        let (dy, height) = if ink.width <= 0.0 || ink.height <= 0.0 {
            (0.0, border.height)
        } else if ink == border {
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
        let child_scroll = if facts.clips_overflow && Some(id) != walk.view.root_piece() {
            walk.view.scroll_offset_in(walk.scroll, id).y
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
            next: facts.first_child,
        })
    }
}
fn style_facts(walk: &mut Walk, id: Piece) -> Option<u16> {
    let styles = walk.styles?;
    let (positioned, clips_overflow) = (walk.view.is_positioned(id), walk.view.clips_overflow(id));
    match walk.view.style_owner(id)? {
        StyleOwner::Node(node) => styles.doc.with_computed_style(node, |cv| {
            let key = StyleKey::element(cv, positioned, clips_overflow);
            cached(walk.cache, id, key, || {
                compute_style_facts(cv, positioned, clips_overflow)
            })
        }),
        StyleOwner::Pseudo(box_id) => styles.pseudo(walk.view, id).map(|pseudo| {
            let key = StyleKey::pseudo(box_id, pseudo.origin, positioned, clips_overflow);
            cached(walk.cache, id, key, || {
                compute_style_facts(&pseudo.style, positioned, clips_overflow)
            })
        }),
    }
}
fn cached(
    cache: &mut PlanStyleCache,
    id: Piece,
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
