// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for cutting the stacking walk by viewport.
use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::NodeId;
use wave_layout::child_index::branchless_partition_point;
use wave_layout::view::{LayoutView, Piece, Rounded};
use wave_layout::FragmentId;
use crate::box_styles::BoxStyles;
use super::stylo::{compute_reach_facts, vertical_reach, FACT_HAS_OUTLINE};
use super::{PlanStyleCache, StyleCacheEntry, StyleKey, FACT_REACHES_OUT, PLAN_STYLE_CACHE_ENTRIES};

const INDEX_CHILD_THRESHOLD: usize = 4;

#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct ParentIndex {
    /// (child, suffix min top, prefix max bottom); unbounded slots carry the running values.
    spans: Box<[(Piece, f32, f32)]>,
    /// Slots whose subtree moves or reaches on its own, visited whatever the band is.
    unbounded: Box<[u32]>,
}

impl ParentIndex {
    fn new(source: &[(Piece, f32, f32)]) -> Self {
        let mut spans = source.to_vec();
        let mut unbounded = Vec::new();
        let mut max_bottom = f32::NEG_INFINITY;
        for (slot, span) in spans.iter_mut().enumerate() {
            if span.1.is_finite() && span.2.is_finite() {
                max_bottom = max_bottom.max(span.2);
            } else {
                unbounded.push(slot as u32);
            }
            span.2 = max_bottom;
        }
        let mut min_top = f32::INFINITY;
        for span in spans.iter_mut().rev() {
            if span.1.is_finite() {
                min_top = min_top.min(span.1);
            }
            span.1 = min_top;
        }
        Self {
            spans: spans.into_boxed_slice(),
            unbounded: unbounded.into_boxed_slice(),
        }
    }

    /// Visit the children that can cross `[top, bottom]`, in descending slot order, with the
    /// unbounded ones always included.
    pub(super) fn visit_rev(&self, top: f32, bottom: f32, mut visit: impl FnMut(Piece)) {
        let lo = branchless_partition_point(&self.spans, |span| span.2 < top);
        let hi = branchless_partition_point(&self.spans, |span| span.1 <= bottom);
        let mut bounded = hi;
        let mut moving = self.unbounded.len();
        loop {
            let next_bounded = (bounded > lo).then(|| bounded - 1);
            let next_moving = moving.checked_sub(1).map(|i| self.unbounded[i] as usize);
            let slot = match (next_bounded, next_moving) {
                (None, None) => break,
                (Some(slot), None) => {
                    bounded -= 1;
                    slot
                }
                (None, Some(slot)) => {
                    moving -= 1;
                    slot
                }
                (Some(slot), Some(moving_slot)) => match moving_slot.cmp(&slot) {
                    std::cmp::Ordering::Greater => {
                        moving -= 1;
                        moving_slot
                    }
                    std::cmp::Ordering::Less => {
                        bounded -= 1;
                        slot
                    }
                    std::cmp::Ordering::Equal => {
                        moving -= 1;
                        bounded -= 1;
                        slot
                    }
                },
            };
            visit(self.spans[slot].0);
        }
    }
}

#[derive(Default)]
pub(super) struct ChildIndex {
    pub(super) parents: FxHashMap<Piece, ParentIndex>,
    /// Style facts by piece index, zero until computed.
    pub(super) facts: Vec<u16>,
    /// Subtree band on the query axis relative to each piece's border origin.
    bands: Vec<(f32, f32)>,
    /// Origin node of a pseudo fragment's style, by piece index.
    pseudo_origins: FxHashMap<u32, u32>,
}

impl ChildIndex {
    fn fact_slot(&mut self, id: Piece) -> usize {
        let slot = id.index() as usize;
        if slot >= self.facts.len() {
            self.facts.resize(slot + 1, 0);
        }
        slot
    }

    pub(super) fn subtree_band(&self, id: Piece) -> Option<(f32, f32)> {
        self.bands.get(id.index() as usize).copied()
    }
}

struct Walk<'a> {
    view: LayoutView<'a>,
    styles: Option<BoxStyles<'a>>,
    cache: &'a mut PlanStyleCache,
    /// One span stack shared by every open frame, each frame owning `[spans_start..]`.
    spans: Vec<(Piece, f32, f32)>,
}

impl ChildIndex {
    pub(super) fn build(
        view: LayoutView,
        styles: Option<BoxStyles<'_>>,
        cache: &mut PlanStyleCache,
    ) -> Self {
        cache.index_builds += 1;
        let mut index = Self::default();
        let Some(root) = view.root_piece() else {
            return index;
        };
        // One allocation for a dense page; a sparse piece index grows the table when cached.
        index.facts.resize(view.len(), 0);
        index
            .bands
            .resize(view.len(), (f32::NEG_INFINITY, f32::INFINITY));
        let mut walk = Walk {
            view,
            styles,
            cache,
            spans: Vec::new(),
        };
        let root_y = view.border_box(root).map_or(0.0, |Rounded(b)| b.y);
        let Some(first) = Frame::new(&mut walk, root, root_y, false) else {
            return index;
        };
        index.add_subtree(&mut walk, first);
        index
    }

    /// Index `root` and everything below it, and return the band that they reach together.
    fn add_subtree(&mut self, walk: &mut Walk, root: Frame) -> (f32, f32) {
        let mut band = (root.top, root.bottom);
        let mut stack = vec![root];
        // Collected first so the map is built with one exact reservation, not a rehash chain.
        let mut indexed: Vec<(Piece, ParentIndex)> = Vec::new();
        loop {
            let next = stack.last_mut().and_then(|top| {
                let child = top.next?;
                top.next = walk.view.next_sibling(child);
                let y = top.y + walk.view.border_box(child).map_or(0.0, |Rounded(b)| b.y);
                Some((child, y, top.transformed))
            });
            if let Some((child, y, transformed)) = next {
                if let Some(frame) = Frame::new(walk, child, y, transformed) {
                    stack.push(frame);
                }
                continue;
            }
            let Some(frame) = stack.pop() else { break };
            let slot = frame.id.index() as usize;
            if slot >= self.bands.len() {
                self.bands
                    .resize(slot + 1, (f32::NEG_INFINITY, f32::INFINITY));
            }
            self.bands[slot] = (frame.top - frame.y, frame.bottom - frame.y);
            band = (frame.top, frame.bottom);
            let start = frame.spans_start;
            if walk.spans.len() - start >= INDEX_CHILD_THRESHOLD {
                indexed.push((frame.id, ParentIndex::new(&walk.spans[start..])));
            } else if !self.parents.is_empty() {
                // The id can be that of a freed parent, whose children are not these.
                self.parents.remove(&frame.id);
            }
            walk.spans.truncate(start);
            if let Some(parent) = stack.last_mut() {
                walk.spans
                    .push((frame.id, frame.top - parent.y, frame.bottom - parent.y));
                parent.top = parent.top.min(frame.top);
                parent.bottom = parent.bottom.max(frame.bottom);
            }
        }
        self.parents.extend(indexed);
        band
    }
}

impl PlanStyleCache {
    /// Index the subtrees in `stale` again, keep the rest and widen their ancestors' bands.
    /// The index goes when `stale` is `None`.
    pub fn repair(
        &mut self,
        view: LayoutView,
        styles: Option<BoxStyles<'_>>,
        stale: Option<Vec<FragmentId>>,
    ) {
        let (Some(mut index), Some(stale)) = (self.index.take(), stale) else {
            return;
        };
        let mut walk = Walk {
            view,
            styles,
            cache: self,
            spans: Vec::new(),
        };
        let stale: FxHashSet<Piece> = stale.into_iter().map(|id| view.piece(id)).collect();
        for piece in &stale {
            index.parents.remove(piece);
            if let Some(band) = index.bands.get_mut(piece.index() as usize) {
                *band = (f32::NEG_INFINITY, f32::INFINITY);
            }
            if let Some(facts) = index.facts.get_mut(piece.index() as usize) {
                *facts = 0;
            }
            index.pseudo_origins.remove(&piece.index());
        }
        for &piece in &stale {
            // The walk from a stale piece around this one comes through here.
            let mut around = std::iter::successors(view.parent(piece), |&id| view.parent(id));
            if around.any(|id| stale.contains(&id)) {
                continue;
            }
            let is_transformed = std::iter::successors(view.parent(piece), |&id| view.parent(id))
                .any(|id| {
                    view.facts(id)
                        .is_some_and(|facts| facts.transform.is_some())
                });
            let Some(root) = Frame::new(&mut walk, piece, 0.0, is_transformed) else {
                continue;
            };
            let band = index.add_subtree(&mut walk, root);
            let mut child = piece;
            let mut y = 0.0f32;
            while let Some(parent) = view.parent(child) {
                let parent_y = y - view.border_box(child).map_or(0.0, |Rounded(b)| b.y);
                let span = (band.0 - parent_y, band.1 - parent_y);
                if let Some(stored) = index.bands.get_mut(parent.index() as usize) {
                    stored.0 = stored.0.min(span.0);
                    stored.1 = stored.1.max(span.1);
                }
                if let Some(parent_index) = index.parents.get_mut(&parent) {
                    let Some(k) = parent_index.spans.iter().position(|s| s.0 == child) else {
                        return;
                    };
                    let slot = k as u32;
                    let place = parent_index.unbounded.binary_search(&slot);
                    if place.is_ok() {
                        break;
                    }
                    if span.0.is_finite() && span.1.is_finite() {
                        if parent_index.spans[k].1 <= span.0 && parent_index.spans[k].2 >= span.1 {
                            break;
                        }
                        for s in &mut parent_index.spans[..=k] {
                            s.1 = s.1.min(span.0);
                        }
                        for s in &mut parent_index.spans[k..] {
                            s.2 = s.2.max(span.1);
                        }
                    } else if let Err(at) = place {
                        let mut unbounded = parent_index.unbounded.to_vec();
                        unbounded.insert(at, slot);
                        parent_index.unbounded = unbounded.into_boxed_slice();
                    }
                }
                child = parent;
                y = parent_y;
            }
        }
        self.index = Some(index);
    }
}

struct Frame {
    id: Piece,
    y: f32,
    transformed: bool,
    top: f32,
    bottom: f32,
    spans_start: usize,
    next: Option<Piece>,
}

impl Frame {
    fn new(walk: &mut Walk, id: Piece, y: f32, ancestor_transformed: bool) -> Option<Self> {
        let facts = walk.view.facts(id)?;
        let transformed = ancestor_transformed || facts.transform.is_some();
        let moving = transformed || facts.is_fixed_position || facts.is_sticky || facts.is_anchored;
        let style = reach_facts(walk, id);
        let reaches = style.is_some_and(|f| f & (FACT_REACHES_OUT | FACT_HAS_OUTLINE) != 0);
        let reach = if reaches {
            reach_of(walk, id)
        } else {
            Some(0.0)
        };
        let Rounded(border) = walk.view.border_box(id)?;
        let ink = walk.view.ink_overflow(id)?;
        let (dy, height) = if ink.width <= 0.0 || ink.height <= 0.0 {
            (0.0, border.height)
        } else if ink == border {
            (0.0, ink.height)
        } else {
            (ink.y, ink.height)
        };
        let (top, bottom) = match reach {
            Some(reach) if !moving && (dy + height + reach).is_finite() => {
                (y + dy - reach, y + dy + height + reach)
            }
            _ => (f32::NEG_INFINITY, f32::INFINITY),
        };
        Some(Self {
            id,
            y,
            transformed,
            top,
            bottom,
            spans_start: walk.spans.len(),
            next: facts.first_child,
        })
    }
}

fn reach_of(walk: &Walk, id: Piece) -> Option<f32> {
    walk.styles?.with_style(walk.view, id, vertical_reach)?
}

fn reach_facts(walk: &Walk, id: Piece) -> Option<u16> {
    walk.styles?.with_style(walk.view, id, compute_reach_facts)
}

/// Cached style facts of `id` and the pseudo origin stored with them.
pub(super) fn dense_facts(cache: &PlanStyleCache, id: Piece) -> Option<(u16, Option<NodeId>)> {
    let index = cache.index.as_ref()?;
    let facts = *index.facts.get(id.index() as usize)?;
    if facts == 0 {
        return None;
    }
    let origin = index
        .pseudo_origins
        .get(&id.index())
        .and_then(|&raw| NodeId::from_raw(raw));
    Some((facts, origin))
}

/// Keep the facts of `id` for the rest of the plan cache's life.
pub(super) fn store_facts(
    cache: &mut PlanStyleCache,
    id: Piece,
    facts: u16,
    origin: Option<NodeId>,
) {
    let Some(index) = cache.index.as_mut() else {
        return;
    };
    let slot = index.fact_slot(id);
    index.facts[slot] = facts;
    if let Some(node) = origin {
        index.pseudo_origins.insert(id.index(), node.raw());
    }
}

/// The style facts of a fragment from the dense table, computed again when not kept yet.
/// The plan cache is dropped on any style or layout change and repair clears stale pieces.
pub(super) fn cached(
    cache: &mut PlanStyleCache,
    id: Piece,
    key: StyleKey,
    compute: impl FnOnce() -> u16,
) -> u16 {
    if let Some(index) = cache.index.as_mut() {
        let slot = index.fact_slot(id);
        let kept = index.facts[slot];
        if kept != 0 {
            return kept;
        }
        let facts = compute();
        index.facts[slot] = facts;
        return facts;
    }
    let at = id.index() as usize % PLAN_STYLE_CACHE_ENTRIES;
    if at >= cache.entries.len() {
        cache.entries.resize(at + 1, None);
    }
    let slot = &mut cache.entries[at];
    if let Some((cached_piece, cached)) = *slot {
        if cached_piece == id && key != StyleKey::default() && cached.key == key {
            return cached.facts;
        }
    }
    let facts = compute();
    *slot = Some((id, StyleCacheEntry { key, facts }));
    facts
}
