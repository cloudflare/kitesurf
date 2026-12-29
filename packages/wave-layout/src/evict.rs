// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Evicted inline cache and the banded query that finds near text.

use rustc_hash::FxHashSet;

use crate::band::{BandFrame, CachedComplexWalk, EvictedWalk, NearSink};
use crate::bits::DenseBits;
use crate::child_index::branchless_partition_point;
use crate::fragment::{Fragment, FragmentPayload, FragmentTree};
use crate::query::ScrollState;
use crate::sort::{ordered_f32, sort_keyed};
use crate::FragmentId;
use crate::LayoutEngine;
use crate::height_with_overflow;
use crate::intersects_range;

/// What besides the fragments decides which text is near the screen. The size of the screen is not
/// in it, because a page gets a layout for a new one.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TextView {
    pub(super) scroll: ScrollState,
    pub(super) keep_extent: Option<(f32, f32)>,
    pub(super) is_eviction_disabled: bool,
}

/// An evicted inline fragment that only the root scroll moves, with its layout y.
#[derive(Clone, Copy, Debug)]
pub(super) struct SimpleEvicted {
    pub(super) id: FragmentId,
    y: f32,
}

/// Evicted inline fragments of the current tree, checked without a walk when only the root scroll
/// changes. Frames that a sticky, transform or scrolled box moves are found by a pruned walk.
#[derive(Debug, Default)]
pub(super) struct EvictedInlines {
    pub(super) simple: Vec<SimpleEvicted>,
    /// Whether a push left `simple` out of ascending `y` order.
    simple_unsorted: bool,
    /// Queries served from this cache, saturating. Bands pay only on repeated views.
    pub(super) simple_queries: u8,
    /// Prefix max of `y + height` over sorted `simple`, so a query finds its first hit in log n,
    /// one envelope per `BAND_BLOCK` entries, and the merged ranges of the last band query.
    band_prefix: Vec<f32>,
    band_blocks: Vec<BandEnvelope>,
    band_hits: Vec<(usize, usize)>,
    /// Whether the three band fields describe the current sorted `simple`.
    pub(super) band_valid: bool,
    /// Partial texts, which only a few giant inline roots have, so they are all checked.
    partials: Vec<SimpleEvicted>,
    /// Complex fragments whose frame only an ancestor clip narrows, so a band query finds them.
    complex_ids: DenseBits,
    /// Complex fragments whose frame scrolls past the root's, so only a walk finds them.
    moving_ids: DenseBits,
    complex_subtrees: DenseBits,
}

/// Push an entry into one banded list, keeping whether it stays sorted.
fn push_banded(entries: &mut Vec<SimpleEvicted>, unsorted: &mut bool, entry: SimpleEvicted) {
    if entries.last().is_some_and(|last| entry.y < last.y) {
        *unsorted = true;
    }
    entries.push(entry);
}

/// Drop the entries of freed fragments from one banded list.
fn retain_banded(entries: &mut Vec<SimpleEvicted>, removed: &DenseBits) {
    if entries.is_empty() {
        return;
    }
    entries.retain(|entry| !removed.contains(entry.id.index()));
}

/// The first `y` and the greatest `y + height` of one `BAND_BLOCK` of the sorted banded list.
#[derive(Clone, Copy, Debug)]
struct BandEnvelope {
    min_top: f32,
    max_bottom: f32,
}

/// One banded list of evicted inlines and the frame that its entries are placed in.
struct BandQuery<'a> {
    entries: &'a mut Vec<SimpleEvicted>,
    use_bands: bool,
    rows: &'a [(f32, f32)],
    prefix: &'a [f32],
    blocks: &'a [BandEnvelope],
    hits: &'a mut Vec<(usize, usize)>,
    complex_ids: &'a DenseBits,
    root_scroll: f32,
    root_band: (f32, f32),
}

/// One evicted inline fragment to reshape, with the frame it moves in and the band to keep.
#[derive(Clone, Copy)]
pub(super) struct ReshapeCandidate {
    pub(super) id: FragmentId,
    pub(super) frame: BandFrame,
    pub(super) band: (f32, f32),
    pub(super) is_complex: bool,
    /// False when `id` is not the fragment that `frame` belongs to.
    pub(super) cacheable: bool,
}

impl EvictedInlines {
    /// Record an evicted inline fragment and, for a frame that scrolls past the root's, the
    /// ancestors to walk to it.
    pub(super) fn insert_entry(
        &mut self,
        id: FragmentId,
        y: f32,
        is_complex: bool,
        is_moving: bool,
        fragments: &FragmentTree,
    ) {
        let is_partial = matches!(
            fragments.get(id).map(Fragment::payload),
            Some(FragmentPayload::LineRange { .. })
        ) && fragments.evicted_layout(id).is_some()
            && fragments.partial_lines(id).is_some();
        let entry = SimpleEvicted { id, y };
        if is_partial {
            self.partials.push(entry);
            return;
        }
        if is_complex {
            self.complex_ids.insert(id.index());
        }
        if is_complex && is_moving {
            self.insert_moving(id, fragments);
            return;
        }
        push_banded(&mut self.simple, &mut self.simple_unsorted, entry);
        self.band_valid = false;
    }

    /// Rebuild the prefix max bottom and block envelopes of `simple`, which is sorted by `y`.
    fn rebuild_band_index(&mut self, fragments: &FragmentTree) {
        self.band_prefix.clear();
        self.band_blocks.clear();
        let mut max_bottom = f32::NEG_INFINITY;
        for (index, entry) in self.simple.iter().enumerate() {
            let height = fragments
                .get(entry.id)
                .map_or(0.0, |fragment| height_with_overflow(fragment, fragments));
            // A NaN bottom is never near, and `f32::max` ignores it, so it bounds nothing.
            let bottom = entry.y + height;
            max_bottom = max_bottom.max(bottom);
            self.band_prefix.push(max_bottom);
            if index.is_multiple_of(BAND_BLOCK) {
                self.band_blocks.push(BandEnvelope {
                    min_top: entry.y,
                    max_bottom: bottom,
                });
            } else if let Some(block) = self.band_blocks.last_mut() {
                block.max_bottom = block.max_bottom.max(bottom);
            }
        }
        self.band_valid = true;
    }

    /// Record a moving complex frame and the ancestors to walk to it.
    fn insert_moving(&mut self, id: FragmentId, fragments: &FragmentTree) {
        self.moving_ids.insert(id.index());
        let mut current = Some(id);
        while let Some(step) = current {
            if !self.complex_subtrees.insert(step.index()) {
                break;
            }
            current = fragments.get(step).and_then(|fragment| fragment.parent);
        }
    }

    /// Forget the fragments of reshaped subtrees. Their ancestors stay in `complex_subtrees`,
    /// which only makes the pruned walk visit them.
    pub(super) fn remove_ids(&mut self, removed: &FxHashSet<FragmentId>) {
        if removed.is_empty() {
            return;
        }
        // The lists hold the far text of the whole page, so each entry only tests a bit.
        let mut gone = DenseBits::default();
        for id in removed {
            gone.insert(id.index());
        }
        retain_banded(&mut self.simple, &gone);
        self.band_valid = false;
        self.partials
            .retain(|entry| !gone.contains(entry.id.index()));
        for &id in removed {
            self.complex_ids.remove(id.index());
            self.moving_ids.remove(id.index());
        }
    }

    /// Drop what a walk recorded, keeping the room `simple` and the bitsets grew for.
    fn reset(&mut self) {
        self.simple.clear();
        self.simple_unsorted = false;
        self.simple_queries = 0;
        self.band_valid = false;
        self.partials.clear();
        self.complex_ids.clear();
        self.moving_ids.clear();
        self.complex_subtrees.clear();
    }

    pub(super) fn shrink(&mut self) {
        self.simple.shrink_to_fit();
        self.band_prefix.shrink_to_fit();
        self.band_blocks.shrink_to_fit();
        self.partials.shrink_to_fit();
        self.complex_ids.shrink();
        self.moving_ids.shrink();
        self.complex_subtrees.shrink();
    }
}

/// A cache needs this many queries and entries before sorting and band search beat a linear scan.
pub(super) const BAND_QUERY_MIN: u8 = 2;
pub(super) const BAND_MIN_ENTRIES: usize = 64;

/// Entries per superblock envelope: one envelope skips 64 offscreen entries in one check.
const BAND_BLOCK: usize = 64;

/// Append the `[lo, hi)` entry ranges whose block envelope reaches `row`, merging the last.
fn push_row_hits(
    hits: &mut Vec<(usize, usize)>,
    blocks: &[BandEnvelope],
    lo: usize,
    hi: usize,
    row: (f32, f32),
) {
    let (top, bottom) = row;
    let mut cursor = lo;
    while cursor < hi {
        let block = cursor / BAND_BLOCK;
        let next = ((block + 1) * BAND_BLOCK).min(hi);
        let skipped = blocks
            .get(block)
            .is_some_and(|envelope| envelope.max_bottom < top || envelope.min_top > bottom);
        if !skipped {
            match hits.last_mut() {
                Some(last) if cursor <= last.1 => last.1 = last.1.max(next),
                _ => hits.push((cursor, next)),
            }
        }
        cursor = next;
    }
}

impl LayoutEngine {
    /// Walk the whole tree once for a new fragment tree, recording the evicted fragments and the
    /// candidates of the current view.
    #[inline(never)]
    pub(super) fn collect_tree_evicted(
        &self,
        reuse: Option<EvictedInlines>,
        cut_columns: &mut FxHashSet<FragmentId>,
        candidates: &mut Vec<ReshapeCandidate>,
    ) -> EvictedInlines {
        let mut cache = reuse.unwrap_or_default();
        cache.reset();
        if !self.fragments.has_evicted() {
            return cache;
        }
        let mut walk = EvictedWalk {
            engine: self,
            cache: &mut cache,
            sink: NearSink::Collect {
                cut_columns,
                candidates,
            },
        };
        self.visit_frames_where(&mut walk);
        cache
    }

    /// The document row bands where text is near, in ascending order and without overlap.
    fn near_rows(&self, scroll: f32, band: (f32, f32), rows: &mut [(f32, f32); 2]) -> usize {
        if self.inline_eviction_disabled {
            rows[0] = (f32::NEG_INFINITY, f32::INFINITY);
            return 1;
        }
        let scroll_rows = (band.0 + scroll, band.1 + scroll);
        let Some(keep) = self.inline_keep_extent else {
            rows[0] = scroll_rows;
            return 1;
        };
        let (first, second) = if keep.0 <= scroll_rows.0 {
            (keep, scroll_rows)
        } else {
            (scroll_rows, keep)
        };
        if second.0 <= first.1 {
            rows[0] = (first.0, first.1.max(second.1));
            1
        } else {
            rows[0] = first;
            rows[1] = second;
            2
        }
    }

    /// Check the cached evicted fragments of a new view. Simple ones need no walk; the rest are
    /// found by a walk pruned to their ancestors.
    #[inline(never)]
    pub(super) fn collect_cached_candidates(
        &self,
        cache: &mut EvictedInlines,
        cut_columns: &mut FxHashSet<FragmentId>,
        candidates: &mut Vec<ReshapeCandidate>,
    ) {
        let Some(root) = self.fragments.root() else {
            return;
        };
        let root_scroll = self.scroll.get(root).y;
        let root_band = self.root_frame().band;
        cache.simple_queries = cache.simple_queries.saturating_add(1);
        let use_bands =
            cache.simple_queries >= BAND_QUERY_MIN && cache.simple.len() > BAND_MIN_ENTRIES;
        if use_bands {
            if cache.simple_unsorted {
                sort_keyed(&mut cache.simple, &mut |entry| (ordered_f32(entry.y), 0));
                cache.simple_unsorted = false;
                cache.band_valid = false;
            }
            if !cache.band_valid {
                cache.rebuild_band_index(&self.fragments);
            }
        }
        let mut rows = [(0.0f32, 0.0f32); 2];
        let row_count = self.near_rows(root_scroll, root_band, &mut rows);
        let rows = &rows[..row_count];
        let banded = BandQuery {
            use_bands,
            entries: &mut cache.simple,
            rows,
            prefix: &cache.band_prefix,
            blocks: &cache.band_blocks,
            hits: &mut cache.band_hits,
            complex_ids: &cache.complex_ids,
            root_scroll,
            root_band,
        };
        self.visit_banded(banded, cut_columns, candidates);
        for entry in &cache.partials {
            let Some(fragment) = self.fragments.get(entry.id) else {
                continue;
            };
            let Some((frame, complex)) = self.frame_of(entry.id) else {
                continue;
            };
            if !self.is_near_candidate(entry.id, fragment, frame) {
                continue;
            }
            self.push_reshape_candidate(
                entry.id,
                fragment,
                frame,
                complex,
                cut_columns,
                candidates,
            );
        }
        if cache.moving_ids.is_empty() {
            return;
        }
        let moving_ids = &cache.moving_ids;
        let subtrees = &cache.complex_subtrees;
        let mut walk = CachedComplexWalk {
            engine: self,
            moving_ids,
            subtrees,
            cut_columns,
            candidates,
        };
        self.visit_frames_where(&mut walk);
    }

    /// Check the entries of one banded list that the rows of the view can reach, and reshape the
    /// near ones. Complex entries take their frame from their ancestors.
    fn visit_banded(
        &self,
        query: BandQuery<'_>,
        cut_columns: &mut FxHashSet<FragmentId>,
        candidates: &mut Vec<ReshapeCandidate>,
    ) {
        let BandQuery {
            entries,
            use_bands,
            rows,
            prefix,
            blocks,
            hits,
            complex_ids,
            root_scroll,
            root_band,
        } = query;
        if entries.is_empty() {
            return;
        }
        hits.clear();
        if use_bands {
            debug_assert_eq!(prefix.len(), entries.len());
            for &(top, bottom) in rows {
                let lo = branchless_partition_point(prefix, |&max_bottom| max_bottom < top);
                let hi = branchless_partition_point(entries, |entry| entry.y <= bottom);
                push_row_hits(hits, blocks, lo, hi, (top, bottom));
            }
        } else {
            hits.push((0, entries.len()));
        }
        let first_row = rows[0];
        let second_row = rows.get(1).copied().unwrap_or(first_row);
        for &(lo, hi) in hits.iter() {
            for entry in &entries[lo..hi] {
                #[cfg(test)]
                crate::lookup_steps::record();
                let Some(fragment) = self.fragments.get(entry.id) else {
                    continue;
                };
                let height = height_with_overflow(fragment, &self.fragments);
                let near = intersects_range(entry.y, height, first_row)
                    || intersects_range(entry.y, height, second_row);
                if !near {
                    continue;
                }
                let is_complex = complex_ids.contains(entry.id.index());
                let frame = if is_complex {
                    let Some((frame, _)) = self.frame_of(entry.id) else {
                        continue;
                    };
                    frame
                } else {
                    BandFrame {
                        y: entry.y,
                        scroll: root_scroll,
                        band: root_band,
                    }
                };
                if !self.is_near_candidate(entry.id, fragment, frame) {
                    continue;
                }
                self.push_reshape_candidate(
                    entry.id,
                    fragment,
                    frame,
                    is_complex,
                    cut_columns,
                    candidates,
                );
            }
        }
    }
}
