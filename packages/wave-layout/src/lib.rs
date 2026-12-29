// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Clean-room wasm32/Workers-native CSS layout engine.

pub mod box_builder;
pub mod box_tree;
mod calc_tree;
pub mod context;
pub mod counters;
mod dirty_nodes;
pub mod far_text;
pub mod fc;
pub mod field_text;
pub mod fragment;
#[cfg(test)]
mod fragment_visits;
pub mod geometry;
mod in_place;
#[cfg(test)]
mod hostile_edit_tests;
#[cfg(test)]
mod incremental_random_tests;
#[cfg(test)]
mod lookup_steps;
pub mod marker_chars;
pub mod query;
mod query_ext;
#[cfg(test)]
mod chrome_match_tests;
#[cfg(test)]
mod freed_blocks_tests;
#[cfg(test)]
mod reshape_tests;
pub mod restyle;
pub mod round_grid;
pub mod sand_style;
#[cfg(test)]
mod sibling_visits;
pub mod sort;
pub mod style_extract;
pub mod child_index;
pub mod view;

use std::cell::OnceCell;
use std::collections::HashMap;
use std::mem::{size_of, size_of_val};
use std::num::NonZeroU32;

use rustc_hash::{FxHashMap, FxHashSet};
use style::selector_parser::PseudoElement;
use wave_dom::{Damage, Document, NodeId};
use wave_text::TextContext;

use crate::box_builder::{
    build_box_tree_with_skips, element_box_style, form_control_metadata_changed, sync_dirty_styles,
};
use crate::box_tree::kept_boxes::KeptBoxes;
use crate::box_tree::{BoxKind, BoxTree, PseudoSource};
use crate::child_index::branchless_partition_point;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::dirty_nodes::DirtyNodes;
use crate::fc::anchor::AnchorMap;
use crate::fc::inline::first_line::FirstLineSource;
use crate::fc::LayoutCtx;
use crate::fragment::{
    Fragment, FragmentInit, FragmentPayload, FragmentTree, LayoutCache, LineItem, PartialLines,
};
use crate::geometry::{Direction, PhysicalPoint, PhysicalRect, PhysicalSize, WritingMode};
use crate::query::{Places, ScrollState};
use crate::sort::{ordered_f32, sort_keyed};
use crate::style_extract::FLAG_SKIPS_CONTENTS;

const _: () = assert!(size_of::<BoxId>() == 4);
const _: () = assert!(size_of::<Option<BoxId>>() == 4);
const _: () = assert!(size_of::<FragmentId>() == 4);
const _: () = assert!(size_of::<Option<FragmentId>>() == 4);
const _: () = assert!(size_of::<LayoutCacheEntry>() == 24);

/// Pages with more boxes than this drop the shaped inline content they keep for the next pass.
pub(crate) const PREPARED_CACHE_BOXES: usize = 2048;

/// Identifier of a layout box.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BoxId(NonZeroU32);

impl BoxId {
    /// An id that no box gets, for a fragment whose box is gone.
    pub(crate) const NO_BOX: Self = Self(NonZeroU32::MAX);

    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Identifier of a layout fragment.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FragmentId(NonZeroU32);

impl FragmentId {
    /// The first fragment id, for a conversion that has no fragment behind it.
    pub(crate) const FIRST: Self = Self(NonZeroU32::MIN);

    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Cached layout result for a box under one constraint hash. Every box has room for one, so it only
/// repeats the size of the fragment, which a container can still change after the layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutCacheEntry {
    pub constraint_hash: u64,
    pub width: f32,
    pub height: f32,
    pub flags: u32,
    pub prev_frag_id: Option<FragmentId>,
}

/// Top-level layout engine owning the box tree, fragment tree, cache, and scroll state.
#[derive(Debug, Default)]
pub struct LayoutEngine {
    boxes: BoxTree,
    calcs: crate::style_extract::CalcStore,
    fragments: FragmentTree,
    cache: LayoutCache,
    scroll: ScrollState,
    has_laid_out: bool,
    last_viewport: (f32, f32),
    last_quirks: bool,
    last_style_epoch: u32,
    last_font_generation: u32,
    cache_hits: u32,
    cache_misses: u32,
    /// Whether an in-place layout attempt put new boxes in the tree before it gave up.
    in_place_changed: bool,
    inline_keep_extent: Option<(f32, f32)>,
    /// Width of the printed page to lay out for, if it is not that of the viewport.
    page_width: Option<f32>,
    inline_eviction_disabled: bool,
    round_grid: Option<(f32, f32)>,
    round_backup: round_grid::RoundBackup,
    /// The first lines of the last layout, for evicted text that gets its lines later. Finding
    /// them visits every box of the page.
    first_line_sources: FxHashMap<BoxId, FirstLineSource>,
    scroll_by_node: HashMap<NodeId, PhysicalPoint>,
    /// Elements with `content-visibility: auto` whose contents the next layout skips.
    auto_skipped: FxHashSet<NodeId>,
    /// The `auto` elements whose contents the current boxes skip.
    auto_skipped_applied: FxHashSet<NodeId>,
    /// Last rendered content size of the `auto` elements that were rendered.
    auto_sizes: FxHashMap<NodeId, (f32, f32)>,
    /// `auto` elements kept laid out because they hold the focused element.
    auto_forced: FxHashSet<NodeId>,
    /// Skipped `auto` elements whose children a geometry read materialized.
    auto_materialized: FxHashSet<NodeId>,
    /// Whether the boxes must be rebuilt for `auto_materialized`.
    auto_boxes_dirty: bool,
    /// Whether `auto_skipped` differs from `auto_skipped_applied`.
    auto_pending: bool,
    /// Reusable buffer for `compute_auto_skipped`.
    auto_scratch: FxHashSet<NodeId>,
    /// Reused answers of the auto-visibility band test for one scroll state.
    auto_band: AutoBandCache,
    laid_out_with: Option<restyle::LayoutInputs>,
    text_left: usize,
    /// Dead line storage that print eviction has not compacted yet.
    print_dead_text: usize,
    /// Where no text near the screen lacked its lines when a frame last looked for some. All that
    /// moves boxes or drops lines has to forget it.
    shaped_view: Option<TextView>,
    /// Evicted inline fragments of the current tree and the frames they move in. Every change to
    /// the tree drops it, so a later view only queries it and walks nothing.
    evicted_inlines: Option<EvictedInlines>,
    places: OnceCell<Places>,
    /// Text fragments that got lines since the last drop or layout, so a drop tests only those.
    shaped_text: Vec<FragmentId>,
    /// Scroll and keep extent of the last drop; None makes the next drop walk the whole page.
    far_state: Option<TextView>,
}

/// What besides the fragments decides which text is near the screen. The size of the screen is not
/// in it, because a page gets a layout for a new one.
#[derive(Clone, Debug, PartialEq)]
struct TextView {
    scroll: ScrollState,
    keep_extent: Option<(f32, f32)>,
    is_eviction_disabled: bool,
}

/// An evicted inline fragment that only the root scroll moves, with its layout y.
#[derive(Clone, Copy, Debug)]
struct SimpleEvicted {
    id: FragmentId,
    y: f32,
}

/// Evicted inline fragments of the current tree, checked without a walk when only the root scroll
/// changes. Frames that a sticky, transform or scrolled box moves are found by a pruned walk.
#[derive(Debug, Default)]
struct EvictedInlines {
    simple: Vec<SimpleEvicted>,
    /// Whether a push left `simple` out of ascending `y` order.
    simple_unsorted: bool,
    /// Queries served from this cache, saturating. Bands pay only on repeated views.
    simple_queries: u8,
    /// Prefix max of `y + height` over sorted `simple`, so a query finds its first hit in log n,
    /// one envelope per `BAND_BLOCK` entries, and the merged ranges of the last band query.
    band_prefix: Vec<f32>,
    band_blocks: Vec<BandEnvelope>,
    band_hits: Vec<(usize, usize)>,
    /// Whether the three band fields describe the current sorted `simple`.
    band_valid: bool,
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
struct ReshapeCandidate {
    id: FragmentId,
    frame: BandFrame,
    band: (f32, f32),
    is_complex: bool,
    /// False when `id` is not the fragment that `frame` belongs to.
    cacheable: bool,
}

impl EvictedInlines {
    /// Record an evicted inline fragment and, for a frame that scrolls past the root's, the
    /// ancestors to walk to it.
    fn insert_entry(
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
    fn remove_ids(&mut self, removed: &FxHashSet<FragmentId>) {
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

    fn shrink(&mut self) {
        self.simple.shrink_to_fit();
        self.band_prefix.shrink_to_fit();
        self.band_blocks.shrink_to_fit();
        self.partials.shrink_to_fit();
        self.complex_ids.shrink();
        self.moving_ids.shrink();
        self.complex_subtrees.shrink();
    }
}

/// A dense bitset by zero-based id. Empty until an id is inserted.
#[derive(Clone, Debug, Default)]
pub(crate) struct DenseBits {
    words: Vec<u64>,
}

/// Words per growth block, so a run of nearby ids reallocates once.
const BITS_BLOCK_WORDS: usize = 8;

impl DenseBits {
    /// Grow to hold `words` words, rounding the room up to a whole block.
    fn grow(&mut self, words: usize) {
        if self.words.len() < words {
            let target = words.div_ceil(BITS_BLOCK_WORDS) * BITS_BLOCK_WORDS;
            self.words.resize(target, 0);
        }
    }

    pub(crate) fn insert(&mut self, bit: u32) -> bool {
        let bit = bit as usize;
        self.grow(bit / 64 + 1);
        let mask = 1u64 << (bit % 64);
        let word = &mut self.words[bit / 64];
        let is_new = *word & mask == 0;
        *word |= mask;
        is_new
    }

    pub(crate) fn remove(&mut self, bit: u32) {
        let bit = bit as usize;
        if let Some(word) = self.words.get_mut(bit / 64) {
            *word &= !(1u64 << (bit % 64));
        }
    }

    pub(crate) fn contains(&self, bit: u32) -> bool {
        let bit = bit as usize;
        self.words
            .get(bit / 64)
            .is_some_and(|word| word & (1u64 << (bit % 64)) != 0)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.words.iter().all(|&word| word == 0)
    }

    /// Forget every id, keeping the room the words grew for.
    pub(crate) fn clear(&mut self) {
        self.words.clear();
    }

    pub(crate) fn shrink(&mut self) {
        self.words.shrink_to_fit();
    }

    /// One more than the highest id that was set, or zero when none was.
    pub(crate) fn last_set(&self) -> usize {
        for (at, &word) in self.words.iter().enumerate().rev() {
            if word != 0 {
                return at * 64 + 64 - word.leading_zeros() as usize;
            }
        }
        0
    }

    /// Drop the trailing words when `slots` ids leave more than half the bitset unused.
    pub(crate) fn trim_to(&mut self, slots: usize) {
        let needed = slots.div_ceil(64);
        if self.words.len() > needed + needed / 2 + 2 {
            self.words.truncate(needed);
            self.words.shrink_to_fit();
        }
    }

    /// Every id that is set, in increasing order.
    pub(crate) fn indices(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(at, &word)| {
            let mut bits = word;
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(u32::try_from(at * 64 + bit).ok()?)
            })
        })
    }
}

/// Per-fragment answers of the `content-visibility: auto` band test at one scroll state.
#[derive(Debug, Default)]
struct AutoBandCache {
    scroll: Option<ScrollState>,
    /// 0 unknown, 1 outside the band, 2 inside it, indexed by fragment index.
    hits: Vec<u8>,
}

impl AutoBandCache {
    /// Keep the answers only for the same scroll, then make room for `slots` fragments.
    fn prepare(&mut self, scroll: &ScrollState, slots: usize) {
        if self.scroll.as_ref() != Some(scroll) {
            self.scroll = Some(scroll.clone());
            self.hits.clear();
        }
        self.hits.resize(slots, 0);
    }

    fn clear(&mut self) {
        self.scroll = None;
        self.hits.clear();
    }

    fn shrink(&mut self) {
        self.hits.shrink_to_fit();
    }

    /// Whether `frag`'s border box reaches the band, remembering the answer for this scroll.
    fn in_band(
        &mut self,
        tree: &FragmentTree,
        frag: FragmentId,
        scroll: &ScrollState,
        band: (f32, f32),
    ) -> bool {
        let index = frag.index() as usize;
        if let Some(&known) = self.hits.get(index) {
            if known != 0 {
                return known == 2;
            }
        }
        let reaches = crate::query::absolute_border_rect(tree, frag, scroll)
            .is_some_and(|rect| intersects_range(rect.y, rect.height, band));
        if let Some(slot) = self.hits.get_mut(index) {
            *slot = if reaches { 2 } else { 1 };
        }
        reaches
    }
}

/// Layout position, scroll offset and visible rows that a fragment passes to its children, from
/// which their own position on screen and the text to keep shaped around them follow.
#[derive(Clone, Copy)]
struct BandFrame {
    y: f32,
    scroll: f32,
    band: (f32, f32),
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
trait FrameWalk {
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
enum NearSink<'a> {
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
struct EvictedWalk<'a> {
    engine: &'a LayoutEngine,
    cache: &'a mut EvictedInlines,
    sink: NearSink<'a>,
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
struct CachedComplexWalk<'a> {
    engine: &'a LayoutEngine,
    moving_ids: &'a DenseBits,
    subtrees: &'a DenseBits,
    cut_columns: &'a mut FxHashSet<FragmentId>,
    candidates: &'a mut Vec<ReshapeCandidate>,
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

#[cfg(test)]
thread_local! {
    /// The boxes and fragments of the last layout that were there while new boxes were built. Both
    /// trees of a page at once are what a load needs the most memory for.
    static KEPT_FOR_BUILD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Set by a test to make the next layout pass panic part way through.
    static PANIC_IN_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Columns lay their text out as one strip before they cut it, so its place there does not say
/// whether it ends up near the screen. Laying them out again keeps all of it shaped.
const ALL_ROWS: (f32, f32) = (f32::NEG_INFINITY, f32::INFINITY);
/// Viewports of height and lines past which a horizontal inline root is giant.
const GIANT_MIN_VIEWPORTS: f32 = 4.0;
const GIANT_MIN_LINES: usize = 256;

/// Dead line bytes that print eviction lets pile up before compacting line storage.
const PRINT_COMPACT_BYTES: usize = 4 * 1024 * 1024;
/// Small pages keep the old fragments for reuse on a width change: laying them out again costs
/// more than their memory, which is not what sets the peak.
const WIDTH_DROP_MIN_FRAGMENTS: usize = 4096;
const WIDTH_DROP_MIN_BOXES: usize = 4096;

/// A cache needs this many queries and entries before sorting and band search beat a linear scan.
const BAND_QUERY_MIN: u8 = 2;
const BAND_MIN_ENTRIES: usize = 64;

/// Entries per superblock envelope: one envelope skips 64 offscreen entries in one check.
const BAND_BLOCK: usize = 64;

fn intersects_range(y: f32, height: f32, range: (f32, f32)) -> bool {
    y + height >= range.0 && y <= range.1
}

fn height_with_overflow(fragment: &Fragment, fragments: &FragmentTree) -> f32 {
    let overflow = fragment.scroll_overflow(fragments).height;
    fragment.border_rect.height.max(overflow)
}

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

fn node_connected_to_document(doc: &Document, node: NodeId) -> bool {
    let root = doc.root();
    let mut current = Some(node);
    while let Some(id) = current {
        if id == root {
            return true;
        }
        let Some(links) = doc.links(id) else {
            return false;
        };
        current = links
            .parent
            .or_else(|| doc.shadow_root_data(id).map(|data| data.host));
    }
    false
}

fn reshape_band_for(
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

/// Resolve the face for `ch` in a box style, as inline layout does.
pub fn resolve_style_font(
    fonts: &wave_text::fonts::FontRegistry,
    style: &crate::style_extract::BoxStyle,
    ch: char,
) -> Option<wave_text::fonts::FontId> {
    crate::fc::inline::resolve_style_font(fonts, style, Some(ch)).map(|resolved| resolved.id)
}

impl LayoutEngine {
    /// Create an empty layout engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Push the `auto` skip set to `doc` so Stylo leaves the offscreen subtrees unstyled.
    /// Returns true when a subtree was unlocked and needs a style pass before its boxes are built.
    pub fn sync_style_skips(&self, doc: &mut Document) -> bool {
        doc.sync_style_skipped(&self.auto_skipped, |node| {
            self.auto_skipped.contains(&node) && !self.auto_materialized.contains(&node)
        })
    }

    /// Rebuild boxes if needed and lay out `doc` into the owned [`FragmentTree`].
    pub fn layout_document(&mut self, doc: &Document, text: &mut TextContext) -> &FragmentTree {
        self.layout_pass(doc, text, false)
    }

    /// Incremental layout pass that preserves clean subtrees and clears layout damage.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn layout_document_incremental(
        &mut self,
        doc: &mut Document,
        text: &mut TextContext,
    ) -> &FragmentTree {
        if self.sync_style_skips(doc) {
            doc.resolve_unlocked_styles();
        }
        let _ = self.layout_pass(doc, text, true);
        // A pass can reveal another `auto` element; its subtree needs styles before the boxes
        // that hold it are built.
        if self.sync_style_skips(doc) {
            doc.resolve_unlocked_styles();
            self.auto_boxes_dirty = true;
            let _ = self.layout_pass(doc, text, true);
        }
        doc.clear_all_layout_dirty();
        doc.clear_replaced_texts();
        doc.clear_unstyled_change();
        // Counters and slots only matter to the boxes, which are up to date now. Left in place,
        // they would ask every later resolve for new boxes until something painted.
        let mut damage = doc.take_damage();
        damage.remove(Damage::LAYOUT | Damage::CONSTRUCT_BOX | Damage::COUNTERS | Damage::SLOTS);
        doc.mark_damage(damage);
        &self.fragments
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn layout_pass(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        incremental: bool,
    ) -> &FragmentTree {
        let _calcs = self.calcs.enter();
        self.far_state = None;
        self.shaped_text.clear();
        const MAX_AUTO_PASSES: usize = 4;
        let mut converged = false;
        for _ in 0..MAX_AUTO_PASSES {
            self.layout_pass_once(doc, text, incremental);
            if !self.refresh_auto_skipped() {
                converged = true;
                break;
            }
        }
        if converged {
            self.record_auto_sizes();
        }
        self.compact_dead_lines();
        &self.fragments
    }

    /// Give back the line storage that column splits and reshapes left behind.
    fn compact_dead_lines(&mut self) {
        if !self.fragments.has_dead_lines() {
            return;
        }
        self.shaped_view = None;
        let freed = self.compact_line_storage();
        if let Some(cache) = self.evicted_inlines.as_mut() {
            cache.remove_ids(&freed);
        }
    }

    /// Compact line storage and return the fragment ids it freed.
    fn compact_line_storage(&mut self) -> FxHashSet<FragmentId> {
        let before = self.fragments.text_bytes();
        self.places.take();
        let freed = self.fragments.compact(&mut self.round_backup);
        let boxes = self.fragments.take_freed_boxes();
        self.cache.forget_freed(&freed, &boxes);
        self.scroll.forget(&freed);
        let freed_bytes = before.saturating_sub(self.fragments.text_bytes());
        self.text_left = self.text_left.saturating_sub(freed_bytes);
        freed
    }

    /// Fill `skipped` with the `content-visibility: auto` elements whose border boxes lie
    /// outside the band around the scroll position: 1.5 viewport heights above it and 2.5 below.
    fn compute_auto_skipped(
        &self,
        skipped: &mut FxHashSet<NodeId>,
        mut band_cache: Option<&mut AutoBandCache>,
    ) {
        skipped.clear();
        let height = self.fragments.viewport().height.max(1.0);
        let band = (-1.5 * height, 2.5 * height);
        let keep = self.inline_keep_extent;
        let forced_empty = self.auto_forced.is_empty();
        for &node in self.boxes.auto_nodes() {
            if !forced_empty && self.auto_forced.contains(&node) {
                continue;
            }
            let mut relevant = false;
            for &frag in self.fragments.fragments_for_node(node) {
                if let Some(rows) = keep {
                    let in_keep = crate::query::absolute_layout_rect(&self.fragments, frag)
                        .is_some_and(|rect| intersects_range(rect.y, rect.height, rows));
                    if in_keep {
                        relevant = true;
                        break;
                    }
                }
                let in_band = match band_cache.as_mut() {
                    Some(cache) => cache.in_band(&self.fragments, frag, &self.scroll, band),
                    None => crate::query::absolute_border_rect(&self.fragments, frag, &self.scroll)
                        .is_some_and(|rect| intersects_range(rect.y, rect.height, band)),
                };
                if in_band {
                    relevant = true;
                    break;
                }
            }
            if !relevant {
                skipped.insert(node);
            }
        }
    }

    /// Recompute the skipped `auto` set and return whether it changed.
    fn refresh_auto_skipped(&mut self) -> bool {
        self.auto_band.clear();
        self.refresh_auto_skipped_with(None)
    }

    fn refresh_auto_skipped_with(&mut self, band_cache: Option<&mut AutoBandCache>) -> bool {
        if self.boxes.auto_nodes().is_empty() || self.inline_eviction_disabled {
            if self.auto_skipped.is_empty() {
                return false;
            }
            self.auto_skipped.clear();
            if !self.auto_materialized.is_empty() {
                self.auto_materialized.clear();
                self.auto_boxes_dirty = true;
            }
            self.auto_pending = !self.auto_skipped_applied.is_empty();
            return true;
        }
        let mut next = std::mem::take(&mut self.auto_scratch);
        self.compute_auto_skipped(&mut next, band_cache);
        if next == self.auto_skipped {
            self.auto_scratch = next;
            return false;
        }
        std::mem::swap(&mut self.auto_skipped, &mut next);
        self.auto_scratch = next;
        let materialized = self.auto_materialized.len();
        self.auto_materialized
            .retain(|node| self.auto_skipped.contains(node));
        if self.auto_materialized.len() != materialized {
            self.auto_boxes_dirty = true;
        }
        self.auto_pending = self.auto_skipped != self.auto_skipped_applied;
        true
    }

    /// Recompute which `auto` elements skip their contents and return whether the current
    /// boxes still need to change.
    pub fn recheck_auto_visibility(&mut self) -> bool {
        self.refresh_auto_skipped();
        self.auto_pending
    }

    /// Whether the current boxes skip a different set than the last layout asked for.
    pub fn auto_visibility_changed(&self) -> bool {
        self.auto_pending
    }

    /// Whether the `auto` element of `node` currently skips its contents.
    pub fn is_auto_skipped(&self, node: NodeId) -> bool {
        self.auto_skipped.contains(&node)
    }

    /// Build and lay out the descendants of the offscreen `auto` boxes that hold `node`, so a
    /// geometry read inside a skipped box matches the browser. The boxes stay skipped.
    pub fn ensure_skipped_descendant_laid_out(
        &mut self,
        doc: &mut Document,
        text: &mut TextContext,
        node: NodeId,
    ) -> bool {
        let mut opened = FxHashSet::default();
        // A skipped box in another one is only known once that one is laid out.
        while self.open_skipped_ancestors(doc, node, &mut opened) {
            if self.sync_style_skips(doc) {
                doc.resolve_unlocked_styles();
            }
            self.auto_boxes_dirty = true;
            self.layout_pass(doc, text, true);
        }
        !opened.is_empty()
    }

    /// Mark the skipped boxes around `node` to be laid out. A box in `opened` is not marked again.
    fn open_skipped_ancestors(
        &mut self,
        doc: &Document,
        node: NodeId,
        opened: &mut FxHashSet<NodeId>,
    ) -> bool {
        if self.auto_skipped.is_empty() || !self.fragments.fragments_for_node(node).is_empty() {
            return false;
        }
        let before = opened.len();
        let mut cur = doc.links(node).and_then(|links| links.parent);
        while let Some(id) = cur {
            if self.auto_skipped.contains(&id) && self.auto_materialized.insert(id) {
                opened.insert(id);
            }
            cur = doc.links(id).and_then(|links| links.parent);
        }
        opened.len() > before
    }

    /// Keep the `auto` elements around the focused `node` laid out while it holds focus.
    /// The walk is over DOM ancestors, because a skipped `auto` box builds no child boxes.
    pub fn set_auto_focus(&mut self, dom: &Document, node: Option<NodeId>) -> bool {
        let mut forced = FxHashSet::default();
        if let Some(node) = node {
            let mut cur = Some(node);
            while let Some(id) = cur {
                if self.boxes.auto_nodes().contains(&id) {
                    forced.insert(id);
                }
                cur = dom.links(id).and_then(|links| links.parent);
            }
        }
        if forced == self.auto_forced {
            return false;
        }
        self.auto_forced = forced;
        self.recheck_auto_visibility()
    }

    /// Remember the content size of every `auto` element that the last layout rendered.
    fn record_auto_sizes(&mut self) {
        if self.boxes.auto_nodes().is_empty() {
            return;
        }
        let mut updates: Vec<(NodeId, (f32, f32))> = Vec::new();
        for &node in self.boxes.auto_nodes() {
            if self.auto_skipped.contains(&node) {
                continue;
            }
            let Some(&frag) = self.fragments.fragments_for_node(node).first() else {
                continue;
            };
            let mut skipped_ancestor = false;
            let mut current = Some(frag);
            while let Some(id) = current {
                let Some(fragment) = self.fragments.get(id) else {
                    break;
                };
                if fragment.skips_contents() {
                    skipped_ancestor = true;
                    break;
                }
                current = fragment.parent;
            }
            if skipped_ancestor {
                continue;
            }
            let Some(fragment) = self.fragments.get(frag) else {
                continue;
            };
            let rect = fragment.content_rect(&self.fragments);
            let size = (rect.width.max(0.0), rect.height.max(0.0));
            let is_changed = self.boxes.auto_size(node).map_or(true, |old| {
                (old.0 - size.0).abs() > 0.001 || (old.1 - size.1).abs() > 0.001
            });
            if is_changed {
                updates.push((node, size));
            }
        }
        for (node, size) in updates {
            self.auto_sizes.insert(node, size);
            self.boxes.set_auto_size(node, size);
        }
    }

    /// Lay out, starting over from cold if the pass unwinds part way. A panic leaves the boxes,
    /// fragments and cache half changed, so none of them can be kept.
    fn layout_pass_once(&mut self, doc: &Document, text: &mut TextContext, incremental: bool) {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.layout_pass_once_inner(doc, text, incremental);
        }));
        if let Err(panic) = done {
            self.has_laid_out = false;
            self.laid_out_with = None;
            self.boxes = BoxTree::new();
            self.fragments.clear();
            self.cache.clear();
            self.scroll = ScrollState::default();
            self.round_backup.release();
            self.first_line_sources.clear();
            self.shaped_view = None;
            self.evicted_inlines = None;
            self.auto_band.clear();
            self.places.take();
            std::panic::resume_unwind(panic);
        }
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn layout_pass_once_inner(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        incremental: bool,
    ) -> &FragmentTree {
        self.boxes.clear_subgrid_names();
        self.shaped_view = None;
        self.evicted_inlines = None;
        self.print_dead_text = 0;
        self.places.take();
        self.fragments.invalidate_child_index();
        let inputs = self.inputs(doc, text);
        let has_same_inputs = self.laid_out_with.as_ref() == Some(&inputs);
        self.laid_out_with = Some(inputs);
        #[cfg(test)]
        PANIC_IN_PASS.with(|flag| {
            if flag.replace(false) {
                panic!("test panic inside a layout pass");
            }
        });
        let viewport = self.page_viewport(doc);
        let viewport_key = (viewport.width, viewport.height);
        let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
        let metadata_changed = form_control_metadata_changed(&self.boxes, doc, Some(&text.fonts));
        let dirty = DirtyNodes::of(doc);
        let needs_other_boxes = dirty.have_form_control(&self.boxes)
            || dirty.may_move_first_letter()
            || metadata_changed;
        let viewport_size_changed = self.has_laid_out && self.last_viewport != viewport_key;
        let quirks_changed = self.has_laid_out && self.last_quirks != quirks;
        let style_epoch = doc.style_epoch();
        let style_epoch_changed = self.has_laid_out && style_epoch != self.last_style_epoch;
        let font_generation = text.fonts.generation();
        let font_generation_changed = self.has_laid_out
            && font_generation != self.last_font_generation
            && !text
                .fonts
                .named_families_since(self.last_font_generation)
                .is_some_and(|names| !names.is_empty());
        let auto_changed = self.auto_pending;
        // A scroll that only flips which `auto` boxes skip their contents needs no new boxes:
        // their styles change in place, and layout reuses every cached subtree around them.
        let auto_clean = auto_changed
            && self.has_laid_out
            && !self.auto_boxes_dirty
            && !quirks_changed
            && !style_epoch_changed
            && !font_generation_changed
            && !needs_other_boxes
            && dirty.nodes().is_empty()
            && doc.child_changes().is_none()
            && !doc.damage().contains(Damage::CONSTRUCT_BOX)
            && !doc.damage().contains(Damage::COUNTERS);
        // A box skipped when the boxes were built has no children, so leaving the skip set needs
        // a rebuild; entering it can still restyle in place.
        let auto_unskips = self.auto_unskips();
        let auto_in_place = auto_clean && self.boxes.root().is_some() && !auto_unskips;
        if auto_clean
            && !auto_unskips
            && self.boxes.root().is_none()
            && self.restyle_auto_islands(doc)
        {
            self.last_style_epoch = style_epoch;
            self.last_font_generation = font_generation;
            return &self.fragments;
        }
        let mut needs_boxes = needs_other_boxes
            || quirks_changed
            || !self.has_laid_out
            || style_epoch_changed
            || self.auto_boxes_dirty
            || (auto_changed && !auto_in_place)
            || self.boxes.root().is_none();
        // New children ask for new boxes too, but it is known where those go. All other damage of
        // that kind can be anywhere.
        let changes = doc.child_changes().filter(|_| !needs_boxes);
        let has_known_changes = changes.is_some();
        if !has_known_changes {
            needs_boxes |= doc.damage().contains(Damage::CONSTRUCT_BOX)
                || doc.damage().contains(Damage::COUNTERS);
        }
        if !needs_boxes || has_known_changes {
            self.boxes.rename_texts(doc.replaced_texts());
            let can_stay =
                incremental && has_same_inputs && !font_generation_changed && !auto_changed;
            let changes = changes.unwrap_or(&[]);
            if can_stay && self.lay_out_in_place(doc, text, &dirty, changes) {
                return &self.fragments;
            }
            // The attempt can put new boxes in the tree before it gives up.
            needs_boxes |= std::mem::take(&mut self.in_place_changed);
        }
        if !needs_boxes && has_known_changes && doc.child_changes_make_boxes() {
            needs_boxes = true;
        }
        let mut added_text = self.added_text();
        let page_scroll = self.capture_scroll_offsets();
        let mut reuse_allowed = self.has_laid_out
            && !quirks_changed
            && !style_epoch_changed
            && !font_generation_changed;
        self.cache.begin_pass();
        // The in-place `auto` restyle finds its boxes through the old fragment tree.
        if !needs_boxes && reuse_allowed {
            needs_boxes = !self.restyle_boxes(doc, &dirty, auto_changed);
        }
        let mut prev_fragments = Box::<FragmentTree>::default();
        std::mem::swap(&mut *prev_fragments, &mut self.fragments);
        let width_changed = viewport_size_changed && self.last_viewport.0 != viewport_key.0;
        if reuse_allowed
            && width_changed
            && prev_fragments.len() >= WIDTH_DROP_MIN_FRAGMENTS
            && self.boxes.len() >= WIDTH_DROP_MIN_BOXES
            && !self.has_grid_shell(&prev_fragments)
        {
            // A width change gives width-dependent boxes new constraints, so the old fragments
            // cannot be copied. Drop the tree, its layouts and its rounding state before the new
            // tree takes their memory.
            prev_fragments.clear();
            self.round_backup.release();
            self.cache.drop_layouts();
            reuse_allowed = false;
        } else {
            self.round_backup.restore(&mut prev_fragments);
        }
        if style_epoch_changed || font_generation_changed {
            self.cache.clear();
        }
        if reuse_allowed && viewport_size_changed && prev_fragments.sticky(0).is_some() {
            // Sticky constraints resolve their insets against the viewport scrollport, and a
            // copied subtree does not re-stick a box that clips inside of it.
            self.forget_layouts_around_sticky_boxes();
        }
        if needs_boxes {
            reuse_allowed = self.rebuild_boxes(
                doc,
                text,
                metadata_changed,
                reuse_allowed,
                &mut prev_fragments,
            );
        }
        if reuse_allowed {
            prev_fragments.index_for_copies();
            self.fragments.reserve_like(&prev_fragments);
        } else {
            prev_fragments.clear();
            added_text = 0;
        }
        self.last_style_epoch = style_epoch;
        self.last_font_generation = font_generation;
        self.cache_hits = 0;
        self.cache_misses = 0;
        let uses_anchors = self.boxes.uses_anchors();
        let anchors = uses_anchors.then(|| AnchorMap::build(Some(doc), &self.boxes));
        let Some(root_box) = self.boxes.root() else {
            self.has_laid_out = true;
            self.last_viewport = viewport_key;
            self.last_quirks = quirks;
            return &self.fragments;
        };
        let root_style = self.boxes.style(root_box);
        let mode = root_style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
        let dir = root_style.map_or(Direction::Ltr, |s| s.direction);
        let mut space =
            ConstraintSpace::for_viewport(viewport.width, viewport.height, mode, dir, quirks);
        space.keep_inline_band = self.layout_keep_band(viewport.height);
        let extent = if self.inline_eviction_disabled {
            None
        } else {
            self.inline_keep_extent
        };
        space.set_keep_inline_extent(extent);
        let mut exclusions = ExclusionSpace::new();
        let first_line_sources =
            crate::fc::inline::first_line::collect_first_line_sources(doc, &self.boxes);
        let has_measured = !self.cache.prepared.is_empty();
        self.cache
            .measures
            .begin_pass(&self.boxes, doc, has_measured);
        self.cache.prepared.begin_pass();
        let (root_frag, copied, hits, misses) = {
            let boxes = &self.boxes;
            let fragments = &mut self.fragments;
            let cache = &mut self.cache;
            let mut ctx = LayoutCtx::new(Some(doc), boxes, text, fragments, cache);
            ctx.first_line_sources = first_line_sources;
            ctx.cache_enabled = reuse_allowed || incremental;
            ctx.has_cell_rows = self.round_grid.is_some();
            if let Some(anchors) = anchors {
                ctx.anchors = OnceCell::from(anchors);
            }
            if reuse_allowed {
                ctx = ctx.with_prev_fragments(&prev_fragments);
            }
            let frag = ctx.layout_child(root_box, &space, &mut exclusions);
            self.first_line_sources = ctx.first_line_sources;
            (frag, ctx.copied, ctx.cache_hits, ctx.cache_misses)
        };
        self.follow_copies(&prev_fragments, copied);
        self.fragments
            .keep_wide_spans(&prev_fragments, |node| doc.links(node).is_some());
        // Reuse copies out of the old tree, so nothing reads it from here on. Rounding allocates,
        // and so do the caller's next steps: keeping the tree would add its size to their peaks.
        prev_fragments.clear();
        self.cache.prepared.end_pass();
        if !self.has_laid_out || self.boxes.len() > PREPARED_CACHE_BOXES {
            self.cache.drop_prepared();
        }
        text.shaper.release_spare();
        self.fragments.drop_undo_log();
        self.fragments.prune_after_pass();
        self.fragments.set_root(root_frag);
        self.fragments.set_viewport(PhysicalSize {
            width: viewport.width,
            height: viewport.height,
        });
        round_grid::round_tree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(round_grid::LAYOUT_UNIT),
            &mut self.round_backup,
        );
        self.text_left = self.fragments.text_bytes().saturating_sub(added_text);
        self.restore_scroll_offsets(doc, page_scroll);
        self.cache_hits = hits;
        self.cache_misses = misses;
        self.has_laid_out = true;
        self.last_viewport = viewport_key;
        self.last_quirks = quirks;
        self.shrink_layout_scratch();
        &self.fragments
    }

    /// True when a tall grid container near the root shapes the page shell, so fixed tracks
    /// keep reusing subtrees across a viewport width change.
    fn has_grid_shell(&self, prev: &FragmentTree) -> bool {
        let Some(root) = prev.root() else {
            return false;
        };
        let Some(root_frag) = prev.get(root) else {
            return false;
        };
        let min_height = root_frag.border_rect.height * 0.25;
        let mut stack = [(root, 0u8); 128];
        let mut len = 1usize;
        let mut visited = 0u32;
        while len > 0 && visited < 128 {
            len -= 1;
            let (id, depth) = stack[len];
            visited += 1;
            let Some(frag) = prev.get(id) else {
                continue;
            };
            if frag.border_rect.height < min_height {
                continue;
            }
            if self
                .boxes
                .get(frag.box_id)
                .is_some_and(|node| node.kind == BoxKind::Grid)
            {
                return true;
            }
            if depth >= 6 {
                continue;
            }
            for child in prev.children(id) {
                if len == stack.len() {
                    break;
                }
                stack[len] = (child, depth + 1);
                len += 1;
            }
        }
        false
    }

    /// Build the boxes again, keeping the cached layouts of the old tree when they still hold.
    #[inline(never)]
    fn rebuild_boxes(
        &mut self,
        doc: &Document,
        text: &TextContext,
        metadata_changed: bool,
        mut reuse_allowed: bool,
        prev_fragments: &mut FragmentTree,
    ) -> bool {
        reuse_allowed &= !metadata_changed;
        if !reuse_allowed {
            // Nothing reads the old boxes and fragments any more, as when a web font arrives.
            // Building the new boxes beside them would make this the peak of the load.
            prev_fragments.clear();
            self.boxes = BoxTree::new();
        }
        #[cfg(test)]
        KEPT_FOR_BUILD.set(self.boxes.len() + prev_fragments.len());
        let keep = reuse_allowed;
        if !keep {
            // Nothing will read the old boxes, fragments or layouts, so drop them before the
            // build instead of keeping them beside the new tree.
            prev_fragments.clear();
            self.boxes = BoxTree::new();
            self.cache.clear();
        }
        let new_boxes = build_box_tree_with_skips(
            doc,
            Some(&text.fonts),
            &self.auto_skipped,
            &self.auto_sizes,
            &self.auto_materialized,
        );
        self.auto_skipped_applied = self.auto_skipped.clone();
        self.auto_pending = false;
        self.auto_boxes_dirty = false;
        if keep {
            self.keep_layouts(&new_boxes, prev_fragments);
        }
        self.boxes = new_boxes;
        reuse_allowed
    }

    /// Give dirty boxes their new styles. Returns whether that is enough, or false if the change
    /// needs other boxes.
    #[inline(never)]
    fn restyle_boxes(
        &mut self,
        doc: &Document,
        dirty: &DirtyNodes<'_>,
        auto_changed: bool,
    ) -> bool {
        if auto_changed {
            self.restyle_auto_boxes(doc);
        }
        if dirty.are_only_texts() {
            // An element around the text can have an equal style at another address by now, and
            // a new style can get the address of its old one.
            self.boxes.clear_computed_style_cache();
            return true;
        }
        let Some(restyled) = sync_dirty_styles(&mut self.boxes, doc) else {
            return false;
        };
        // The hash of a style leaves some values out, so the key of an old layout can still fit a
        // box that has a new style.
        for id in restyled {
            self.cache.prepared.forget_around(&self.boxes, id);
            self.cache.invalidate_box(id);
        }
        true
    }

    /// True when an `auto` box skipped when the boxes were built is now unskipped, so its
    /// children have to be built again.
    fn auto_unskips(&self) -> bool {
        self.auto_skipped_applied
            .difference(&self.auto_skipped)
            .next()
            .is_some()
    }

    /// Give the `auto` boxes whose visibility flipped their new styles in place. Their cached
    /// layouts and those of their ancestors are dropped; everything else keeps its layout.
    fn restyle_auto_boxes(&mut self, doc: &Document) {
        if !self.auto_pending {
            return;
        }
        let flipped: Vec<NodeId> = self
            .auto_skipped
            .symmetric_difference(&self.auto_skipped_applied)
            .copied()
            .collect();
        let mut boxes: Vec<BoxId> = Vec::new();
        for node in flipped {
            for &frag in self.fragments.fragments_for_node(node) {
                if let Some(box_id) = self.fragments.get(frag).map(|fragment| fragment.box_id) {
                    if !boxes.contains(&box_id) {
                        boxes.push(box_id);
                    }
                }
            }
        }
        let mut updates = Vec::new();
        for box_id in boxes {
            let Some(node) = self.boxes.get(box_id).and_then(|node| node.node_id) else {
                continue;
            };
            let Some(el) = doc.element(node) else {
                continue;
            };
            let Some(style) = doc.with_computed_style(node, |computed| {
                let mut style = element_box_style(doc, node, el, computed);
                if self.auto_skipped.contains(&node) {
                    style.skip_auto_contents();
                    if let Some(size) = self.auto_sizes.get(&node).copied() {
                        style.apply_remembered_size(size);
                    }
                }
                style
            }) else {
                continue;
            };
            let hash = style.hash64();
            let sid = self
                .boxes
                .find_style_with_hash(&style, hash)
                .unwrap_or_else(|| self.boxes.push_style_hashed(style, hash));
            updates.push((box_id, sid));
        }
        self.boxes.set_auto_skipped(self.auto_skipped.clone());
        self.auto_skipped_applied = self.auto_skipped.clone();
        self.auto_pending = false;
        for id in self.boxes.restyle_boxes(updates) {
            self.cache.prepared.forget_around(&self.boxes, id);
            let mut current = Some(id);
            while let Some(ancestor) = current {
                self.cache.invalidate_box(ancestor);
                current = self.boxes.get(ancestor).and_then(|node| node.parent);
            }
        }
    }

    /// Give the `auto` islands whose visibility flipped their new styles in place when only
    /// their paint skipping changed. Returns false when any flip moves layout.
    fn restyle_auto_islands(&mut self, doc: &Document) -> bool {
        let flipped: Vec<NodeId> = self
            .auto_skipped
            .symmetric_difference(&self.auto_skipped_applied)
            .copied()
            .collect();
        let mut updates = Vec::new();
        for &node in &flipped {
            let frags: Vec<FragmentId> = self.fragments.fragments_for_node(node).to_vec();
            let mut seen: Vec<BoxId> = Vec::new();
            for frag in frags {
                let Some(box_id) = self.fragments.get(frag).map(|fragment| fragment.box_id) else {
                    continue;
                };
                if seen.contains(&box_id) {
                    continue;
                }
                seen.push(box_id);
                let Some(old) = self.boxes.style(box_id).cloned() else {
                    return false;
                };
                let Some(el) = doc.element(node) else {
                    return false;
                };
                let Some(new) = doc.with_computed_style(node, |computed| {
                    let mut style = element_box_style(doc, node, el, computed);
                    if self.auto_skipped.contains(&node) {
                        style.skip_auto_contents();
                        if let Some(size) = self.auto_sizes.get(&node).copied() {
                            style.apply_remembered_size(size);
                        }
                    }
                    style
                }) else {
                    return false;
                };
                let mut old_cmp = old.clone();
                old_cmp.flags &= !FLAG_SKIPS_CONTENTS;
                let mut new_cmp = new.clone();
                new_cmp.flags &= !FLAG_SKIPS_CONTENTS;
                if old_cmp != new_cmp {
                    return false;
                }
                if old != new {
                    let hash = new.hash64();
                    let sid = self
                        .boxes
                        .find_style_with_hash(&new, hash)
                        .unwrap_or_else(|| self.boxes.push_style_hashed(new, hash));
                    updates.push((box_id, sid));
                }
            }
        }
        self.boxes.set_auto_skipped(self.auto_skipped.clone());
        self.auto_skipped_applied = self.auto_skipped.clone();
        self.auto_pending = false;
        self.boxes.restyle_boxes(updates);
        for node in flipped {
            let skip = self.auto_skipped.contains(&node);
            let frags: Vec<FragmentId> = self.fragments.fragments_for_node(node).to_vec();
            for frag in frags {
                self.fragments.set_skips_contents(frag, skip);
            }
        }
        true
    }

    /// Carry the cached layouts of unchanged boxes over to their ids in `new_boxes`. A subgrid has
    /// to start over, because its line names change when an item before it moves it.
    #[inline(never)]
    fn keep_layouts(&mut self, new_boxes: &BoxTree, fragments: &mut FragmentTree) {
        let kept = KeptBoxes::between(&self.boxes, new_boxes);
        fragments.renumber_boxes(|id| kept.new_id(id));
        self.cache
            .keep_boxes(|id| kept.new_id(id).filter(|&id| !new_boxes.is_subgrid(id)));
        self.forget_layouts_around_changed_text(new_boxes, &kept);
    }

    /// A counter or quote can change generated text far from the restyled element, where every
    /// node is clean. Drop the cached layouts that contain such text, or it keeps its old value.
    fn forget_layouts_around_changed_text(&mut self, new_boxes: &BoxTree, kept: &KeptBoxes) {
        let mut visited = FxHashSet::default();
        for text in self.boxes.changed_generated_text(new_boxes, kept) {
            let mut current = Some(text);
            while let Some(id) = current.filter(|&id| visited.insert(id)) {
                self.cache.invalidate_box(id);
                current = new_boxes.get(id).and_then(|node| node.parent);
            }
        }
    }

    /// Point the cached layouts at the copies that this pass made of their fragments. A probe may
    /// have dropped its copy, and the id can belong to another box by now.
    fn follow_copies(&mut self, old: &FragmentTree, copied: Vec<(FragmentId, FragmentId)>) {
        let box_in = |tree: &FragmentTree, id| tree.get(id).map(|fragment| fragment.box_id);
        let highest = copied.iter().map(|&(from, _)| from.index()).max();
        let mut copies = vec![None; highest.map_or(0, |index| index as usize + 1)];
        for (from, to) in copied {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if box_in(old, from) == box_in(&self.fragments, to) {
                copies[from.index() as usize] = Some(to);
            }
        }
        let copy_of = |id: FragmentId| copies.get(id.index() as usize).copied().flatten();
        self.cache.finish_pass(copy_of);
        self.fragments.keep_copied_layouts(old, copy_of);
    }

    /// A sticky box moves with the viewport, so nothing around it can be a copy of its last layout.
    #[inline(never)]
    fn forget_layouts_around_sticky_boxes(&mut self) {
        let mut stack: Vec<_> = self.boxes.root().into_iter().collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.boxes.get(id) else {
                continue;
            };
            let position = self.boxes.style_by_id(node.style_id).position;
            if position == crate::style_extract::PositionKind::Sticky {
                let mut current = Some(id);
                while let Some(ancestor) = current {
                    self.cache.forget_layout(ancestor);
                    current = self.boxes.get(ancestor).and_then(|node| node.parent);
                }
            }
            stack.extend(self.boxes.children(id));
        }
    }

    /// The scroll key of the root.
    fn root_scroll_key(&self) -> Option<FragmentId> {
        self.fragments.root()
    }

    /// Keep the offsets by node, because a layout gives the fragments other ids. Only a box that
    /// scrolled has one. The stand-in for a box that is gone has no place, and keeps its offset.
    fn capture_scroll_offsets(&mut self) -> Option<PhysicalPoint> {
        let root = self.root_scroll_key()?;
        let page_scroll = self.scroll.get(root);
        let tree = &self.fragments;
        let placed = self.scroll.offsets().filter_map(|(id, offset)| {
            let fragment = tree.get(id)?;
            let node = fragment.node_id?;
            let is_placed = id == root || fragment.parent.is_some();
            let is_first = tree.fragments_for_node(node).first() == Some(&id);
            (is_placed && is_first).then_some((node, offset))
        });
        for (node, offset) in placed {
            if offset.x != 0.0 || offset.y != 0.0 {
                self.scroll_by_node.insert(node, offset);
            } else {
                self.scroll_by_node.remove(&node);
            }
        }
        Some(page_scroll)
    }

    fn restore_scroll_offsets(&mut self, doc: &Document, page_scroll: Option<PhysicalPoint>) {
        self.scroll = ScrollState::default();
        let mut dropped = Vec::new();
        for (&node, &offset) in &self.scroll_by_node {
            let id = self
                .fragments
                .fragments_for_node(node)
                .first()
                .copied()
                .or_else(|| self.fragments.inline_fragment_for_node(node));
            if let Some(id) = id {
                self.scroll.set(id, offset);
                continue;
            }
            if !node_connected_to_document(doc, node) {
                dropped.push(node);
                continue;
            }
            let id = self.fragments.alloc_fragment(FragmentInit::new(
                BoxId::NO_BOX,
                Some(node),
                PhysicalRect::default(),
            ));
            self.scroll.set(id, offset);
        }
        for node in dropped {
            self.scroll_by_node.remove(&node);
        }
        if let (Some(root), Some(page_scroll)) = (self.root_scroll_key(), page_scroll) {
            self.scroll.set(root, page_scroll);
        }
    }

    fn layout_keep_band(&self, viewport_height: f32) -> (f32, f32) {
        if self.inline_eviction_disabled {
            return (f32::NEG_INFINITY, f32::INFINITY);
        }
        let vh = viewport_height.max(1.0);
        (-2.0 * vh, 3.0 * vh)
    }

    /// Set the fragment rounding grid, or `None` for the 1/64 px layout unit.
    pub fn set_round_grid(&mut self, grid: Option<(f32, f32)>) {
        let ok = |v: f32| v.is_finite() && v >= 1.0;
        self.round_grid = grid.filter(|&(w, h)| ok(w) && ok(h));
    }

    /// Keep inline roots overlapping the document rows `top..bottom` shaped.
    pub fn set_inline_keep_extent(&mut self, extent: Option<(f32, f32)>) -> bool {
        self.inline_keep_extent = extent;
        self.recheck_auto_visibility()
    }

    /// Lay the next passes out for a page this wide instead of the viewport. Returns whether that
    /// changes the width.
    pub fn set_page_width(&mut self, width: Option<f32>) -> bool {
        std::mem::replace(&mut self.page_width, width) != width
    }

    pub(crate) fn page_viewport(&self, doc: &Document) -> wave_dom::Viewport {
        let mut viewport = doc.viewport();
        viewport.width = self.page_width.unwrap_or(viewport.width);
        viewport
    }

    /// Document rows whose inline roots layout must keep shaped.
    pub fn inline_keep_extent(&self) -> Option<(f32, f32)> {
        self.inline_keep_extent
    }

    /// Enable or disable offscreen inline text eviction during layout.
    pub fn set_inline_eviction_enabled(&mut self, enabled: bool) -> bool {
        self.inline_eviction_disabled = !enabled;
        self.recheck_auto_visibility()
    }

    /// Set the root scroll offset used by geometry and hit-test queries.
    pub fn set_page_scroll(&mut self, x: f32, y: f32) -> bool {
        if let Some(root) = self.root_scroll_key() {
            self.scroll.set(root, PhysicalPoint { x, y });
        }
        self.recheck_auto_visibility()
    }

    /// Move the scroll and keep extent for one frame and recheck auto visibility once, keeping
    /// the band answers for `finish_scroll_frame`.
    pub fn set_scroll_and_keep_extent(
        &mut self,
        x: f32,
        y: f32,
        extent: Option<(f32, f32)>,
    ) -> bool {
        if let Some(root) = self.root_scroll_key() {
            self.scroll.set(root, PhysicalPoint { x, y });
        }
        self.inline_keep_extent = extent;
        self.auto_band.clear();
        self.auto_band
            .prepare(&self.scroll, self.fragments.slot_count());
        let mut cache = std::mem::take(&mut self.auto_band);
        let changed = self.refresh_auto_skipped_with(Some(&mut cache));
        self.auto_band = cache;
        changed
    }

    /// Restore the keep extent after a frame and recheck auto visibility, reusing the band
    /// answers of `set_scroll_and_keep_extent` while the fragments did not change.
    pub fn finish_scroll_frame(
        &mut self,
        extent: Option<(f32, f32)>,
        fragments_changed: bool,
    ) -> bool {
        self.inline_keep_extent = extent;
        if fragments_changed {
            self.auto_band.clear();
        }
        self.auto_band
            .prepare(&self.scroll, self.fragments.slot_count());
        let mut cache = std::mem::take(&mut self.auto_band);
        let changed = self.refresh_auto_skipped_with(Some(&mut cache));
        self.auto_band = cache;
        changed
    }

    /// Re-shape evicted inline blocks that intersect the current visible band. Finding them visits
    /// every fragment of the page, so frames of the same view look only once.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn ensure_visible_inline_shaped(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
    ) -> usize {
        self.ensure_visible_inline_shaped_inner(doc, text)
    }

    fn ensure_visible_inline_shaped_inner(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
    ) -> usize {
        let _calcs = self.calcs.enter();
        let view = TextView {
            scroll: self.scroll.clone(),
            keep_extent: self.inline_keep_extent,
            is_eviction_disabled: self.inline_eviction_disabled,
        };
        if self.shaped_view.as_ref() == Some(&view) {
            return 0;
        }
        self.materialize_freed_in_band(doc, text);
        let cached = self.evicted_inlines.take();
        let mut reuse = None;
        let mut total_reshaped = 0usize;
        if let Some(mut cache) = cached {
            let mut candidates = Vec::new();
            let mut cut_columns = FxHashSet::default();
            self.collect_cached_candidates(&mut cache, &mut cut_columns, &mut candidates);
            if candidates.is_empty() {
                self.evicted_inlines = Some(cache);
                self.shaped_view = Some(view);
                return 0;
            }
            self.shaped_view = None;
            let (reshaped, is_valid, pending) =
                self.reshape_candidates(doc, text, candidates, &mut cache);
            if is_valid && !pending {
                self.evicted_inlines = Some(cache);
                self.shaped_view = Some(view);
                return reshaped;
            }
            if reshaped == 0 {
                return 0;
            }
            total_reshaped = reshaped;
            reuse = Some(cache);
        }
        let mut cut_columns = FxHashSet::default();
        let mut candidates = Vec::new();
        let mut cache = self.collect_tree_evicted(reuse, &mut cut_columns, &mut candidates);
        if candidates.is_empty() {
            self.evicted_inlines = Some(cache);
            self.shaped_view = Some(view);
            return total_reshaped;
        }
        self.shaped_view = None;
        let (reshaped, is_valid, pending) =
            self.reshape_candidates(doc, text, candidates, &mut cache);
        if is_valid && !pending {
            self.evicted_inlines = Some(cache);
            self.shaped_view = Some(view);
        }
        total_reshaped + reshaped
    }

    /// Reshape the candidates of one view, updating `cache` when the reshapes only changed their
    /// own subtrees. The bools say whether the cache holds and whether anything near it is left.
    fn reshape_candidates(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        candidates: Vec<ReshapeCandidate>,
        cache: &mut EvictedInlines,
    ) -> (usize, bool, bool) {
        let mut reshaped = 0usize;
        let mut removed: FxHashSet<FragmentId> = FxHashSet::default();
        let mut is_valid = true;
        let mut pending = false;
        let mut old_ids: Vec<FragmentId> = Vec::new();
        let mut partials: Vec<(FragmentId, BandFrame, bool)> = Vec::new();
        let mut stack: Vec<(FragmentId, BandFrame, bool)> = Vec::with_capacity(64);
        for candidate in candidates {
            // Reshaping a paragraph lays out the inline blocks in it again. Reshaping their old
            // fragments too would point their text at fragments that are no longer in the tree.
            if self.fragments.is_detached(candidate.id) {
                removed.insert(candidate.id);
                continue;
            }
            let old_id = self.fragments.text_owner(candidate.id);
            let is_incremental = is_valid && candidate.cacheable && old_id == candidate.id;
            let old_rect = self
                .fragments
                .get(old_id)
                .map(|fragment| fragment.border_rect);
            if is_incremental {
                self.collect_subtree_ids(old_id, &mut old_ids);
            }
            let abs_y = candidate.frame.y - candidate.frame.scroll;
            if !self.reshape_evicted_inline(doc, text, candidate.id, abs_y, candidate.band) {
                pending = true;
                continue;
            }
            reshaped += 1;
            if !is_incremental {
                is_valid = false;
                continue;
            }
            let new_rect = self
                .fragments
                .get(old_id)
                .map(|fragment| fragment.border_rect);
            if new_rect != old_rect {
                is_valid = false;
                continue;
            }
            removed.extend(old_ids.iter().copied());
            self.add_subtree_evicted(
                cache,
                old_id,
                candidate.frame,
                candidate.is_complex,
                &mut stack,
                &mut pending,
            );
            if let Some(fragment) = self.fragments.get(old_id) {
                if self.partial_lines(old_id, fragment).is_some() {
                    partials.push((old_id, candidate.frame, candidate.is_complex));
                }
            }
        }
        if is_valid {
            cache.remove_ids(&removed);
            for (id, frame, is_complex) in partials {
                let Some(fragment) = self.fragments.get(id) else {
                    continue;
                };
                let is_moving = self.frame_moves_at(id, frame, is_complex);
                cache.insert_entry(id, frame.y, is_complex, is_moving, &self.fragments);
            }
        }
        (reshaped, is_valid, pending)
    }

    /// Fill `ids` with the subtree of `root`, including `root`.
    fn collect_subtree_ids(&self, root: FragmentId, ids: &mut Vec<FragmentId>) {
        ids.clear();
        ids.push(root);
        let mut index = 0;
        while index < ids.len() {
            let id = ids[index];
            index += 1;
            for child in self.fragments.children(id) {
                ids.push(child);
            }
        }
    }

    /// Record the evicted inlines that a reshape left in `old_id`, in the candidate's frame.
    fn add_subtree_evicted(
        &mut self,
        cache: &mut EvictedInlines,
        old_id: FragmentId,
        frame: BandFrame,
        is_complex: bool,
        stack: &mut Vec<(FragmentId, BandFrame, bool)>,
        pending: &mut bool,
    ) {
        let Some(fragment) = self.fragments.get(old_id) else {
            return;
        };
        let is_root = Some(old_id) == self.fragments.root();
        let inside = if is_complex || is_root {
            self.band_frame_inside(old_id, fragment, frame)
        } else {
            frame
        };
        if self.record_evicted_fragment(cache, old_id, fragment, frame, is_complex) {
            *pending = true;
        }
        stack.clear();
        for child in self.fragments.children(old_id) {
            stack.push((child, inside, is_complex));
        }
        stack.reverse();
        if stack.is_empty() {
            return;
        }
        let mut walk = EvictedWalk {
            engine: self,
            cache,
            sink: NearSink::Pending(pending),
        };
        self.visit_frames_with_stack(stack, &mut walk);
    }

    /// Drop the lines of text far from the kept print rows, keeping lookups that eviction cannot
    /// change and compacting line storage only after enough dead lines have piled up.
    pub fn evict_far_text_for_print(&mut self) {
        let _calcs = self.calcs.enter();
        let limit = crate::far_text::TEXT_BUDGET.max(2 * self.text_left);
        if !self.inline_eviction_disabled && self.fragments.text_bytes() > limit {
            self.drop_far_lines_for_print();
        }
    }

    /// Drop the lines that a print rebuilt far from the view once the print has finished.
    pub fn release_far_text_for_print(&mut self) {
        let _calcs = self.calcs.enter();
        if !self.inline_eviction_disabled {
            self.drop_far_lines_for_print();
        }
    }

    fn drop_far_lines_for_print(&mut self) {
        self.shaped_view = None;
        self.evicted_inlines = None;
        let (around_scrolled, band) = (self.around_scrolled(), self.root_frame().band);
        let mut far = Vec::new();
        for id in self.fragments.evicted_layouts.keys() {
            let Some(f) = self.fragments.get(id) else {
                continue;
            };
            if !matches!(f.payload(), FragmentPayload::LineRange { .. })
                || self.print_rows_unknown(id, f)
                || around_scrolled.contains(&id)
            {
                continue;
            }
            let rect = crate::query::absolute_border_rect(&self.fragments, id, &self.scroll);
            let height = height_with_overflow(f, &self.fragments);
            // The page that prints next keeps its rows, or it would have to shape them again.
            let is_kept = |y: f32| {
                crate::intersects_range(y, height, band)
                    || self
                        .inline_keep_extent
                        .is_some_and(|rows| crate::intersects_range(y, height, rows))
            };
            if rect.is_some_and(|r| !is_kept(r.y)) {
                far.push(id);
            }
        }
        let mut freed = 0usize;
        for id in far {
            freed += self.line_storage_bytes(id);
            let payload = self.fragments.evict_text(id);
            self.round_backup.set_payload(id, payload);
        }
        self.print_dead_text += freed;
        self.places.take();
        // Eviction and compaction change neither child links nor ink boxes, so the child index
        // and its spans stay right.
        if self.print_dead_text >= PRINT_COMPACT_BYTES {
            let replaced = self.fragments.compact(&mut self.round_backup);
            let boxes = self.fragments.take_freed_boxes();
            self.cache.forget_freed(&replaced, &boxes);
            self.scroll.forget(&replaced);
            self.print_dead_text = 0;
            self.text_left = self.fragments.text_bytes();
        }
    }

    /// Whether the rows of the text in `id` depend on more than its box, as far text does.
    fn print_rows_unknown(&self, id: FragmentId, fragment: &Fragment) -> bool {
        let is_moved = |matrix: [f32; 6]| matrix[..4] == [1.0, 0.0, 0.0, 1.0];
        matches!(fragment.payload(), FragmentPayload::Columns(_))
            || self
                .fragments
                .transform(id)
                .is_some_and(|matrix| !is_moved(matrix))
            || self.fragments.perspective_transform(id).is_some()
    }

    /// Bytes of the lines, items and glyphs that the text of `id` holds.
    fn line_storage_bytes(&self, id: FragmentId) -> usize {
        let Some(fragment) = self.fragments.get(id) else {
            return 0;
        };
        let lines = self.fragments.lines_for(fragment);
        let mut bytes = size_of_val(lines);
        for line in lines {
            let items = self.fragments.line_items(line);
            bytes += size_of_val(items);
            for item in items {
                let LineItem::TextRun {
                    glyph_start,
                    glyph_len,
                    ..
                } = item
                else {
                    continue;
                };
                let start = *glyph_start as usize;
                let end = start.saturating_add(*glyph_len as usize);
                let glyphs = self.fragments.glyphs().get(start..end).unwrap_or(&[]);
                bytes += size_of_val(glyphs);
            }
        }
        bytes
    }

    /// Re-shape the evicted text around `id` and nothing else on the page. The outermost evicted
    /// fragment is the one to lay out, since only that gives the inline blocks in it their size.
    pub fn ensure_inline_shaped(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: FragmentId,
    ) -> bool {
        let _calcs = self.calcs.enter();
        self.shaped_view = None;
        self.evicted_inlines = None;
        if self.ensure_columns_shaped(doc, text, id) {
            return true;
        }
        if self.fragments.is_detached(id) {
            return false;
        }
        let mut path = Vec::new();
        let (mut top, mut current) = (0.0f32, Some(id));
        while let Some(step) = current {
            #[cfg(test)]
            crate::lookup_steps::record();
            let Some(fragment) = self.fragments.get(step).copied() else {
                break;
            };
            top += fragment.border_rect.y;
            path.push((step, fragment));
            current = fragment.parent;
        }
        let is_evicted = |(_, fragment): &(FragmentId, Fragment)| {
            matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
        };
        let Some(outermost) = path.iter().rposition(is_evicted) else {
            return false;
        };
        let mut outer = self.root_frame();
        for (step, fragment) in path[outermost + 1..].iter().rev() {
            let frame = self.band_frame_at(*step, fragment, outer);
            outer = self.band_frame_inside(*step, fragment, frame);
        }
        let (target, fragment) = path[outermost];
        let frame = self.band_frame_at(target, &fragment, outer);
        let abs_y = frame.y - frame.scroll;
        let extent = (top, top + path[0].1.border_rect.height.max(1.0));
        let disabled = self.inline_eviction_disabled;
        let band = reshape_band_for(frame.band, Some(extent), frame.scroll, disabled);
        self.reshape_evicted_inline(doc, text, target, abs_y, band)
    }

    /// Shape all text in the columns around `id` if they cut evicted text. A cut goes between two
    /// lines, so until there are lines every box after it can be off by the height of one.
    pub fn ensure_columns_shaped(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: FragmentId,
    ) -> bool {
        let _calcs = self.calcs.enter();
        if !self.fragments.has_evicted() {
            return false;
        }
        let Some(columns) = self.outermost_columns(id) else {
            return false;
        };
        let is_first_look = self.fragments.note_checked_columns(columns);
        is_first_look
            && self.cuts_evicted_text(columns)
            && self.reshape_evicted_inline(doc, text, columns, 0.0, ALL_ROWS)
    }

    /// The columns that have to be laid out again for a cut in them to move. There are none inside
    /// evicted text, which has to come first because it gives an inline block its width.
    fn outermost_columns(&self, id: FragmentId) -> Option<FragmentId> {
        let mut found = None;
        let mut current = Some(id);
        while let Some(id) = current {
            let fragment = self.fragments.get(id)?;
            match fragment.payload() {
                FragmentPayload::Columns(_) => found = Some(id),
                FragmentPayload::EvictedInline { .. } => found = None,
                _ => {}
            }
            current = fragment.parent;
        }
        found
    }

    fn cuts_evicted_text(&self, columns: FragmentId) -> bool {
        let mut stack = vec![columns];
        while let Some(id) = stack.pop() {
            #[cfg(test)]
            crate::lookup_steps::record();
            let Some(fragment) = self.fragments.get(id) else {
                continue;
            };
            let is_evicted = matches!(fragment.payload(), FragmentPayload::EvictedInline { .. });
            if is_evicted && self.is_cut(fragment) {
                return true;
            }
            stack.extend(self.fragments.children(id));
        }
        false
    }

    /// Whether columns put the box of `fragment` in several places. A box without a node does not
    /// tell, and counts as cut in columns: laying them out again is right for whole boxes too.
    fn is_cut(&self, fragment: &Fragment) -> bool {
        if let Some(node) = fragment.node_id {
            return self.fragments.fragments_for_node(node).len() > 1;
        }
        let parent = fragment.parent.and_then(|id| self.fragments.get(id));
        parent.is_some_and(|parent| {
            matches!(parent.payload(), FragmentPayload::Columns(_)) || self.is_cut(parent)
        })
    }

    fn root_frame(&self) -> BandFrame {
        BandFrame::at_root(self.last_viewport.1)
    }

    /// The frame of `id` in the one that its parent has for it. What moves a box on screen and not
    /// in the layout counts as scrolling, and a fixed box does not scroll at all.
    fn band_frame_at(&self, id: FragmentId, fragment: &Fragment, outer: BandFrame) -> BandFrame {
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

    fn band_frame_inside(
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

    /// Whether the frame of `id` scrolls past the root's at some scroll, so a band query cannot
    /// place it. A box that is sticky or fixed, or that is inside one or inside a scroller, moves.
    fn frame_moves_at(&self, id: FragmentId, frame: BandFrame, is_complex: bool) -> bool {
        if self.frame_moves(frame) {
            return true;
        }
        if !is_complex {
            return false;
        }
        let root = self.fragments.root();
        let mut current = Some(id);
        while let Some(step) = current {
            let Some(fragment) = self.fragments.get(step) else {
                break;
            };
            let sticky = matches!(fragment.payload(), FragmentPayload::Sticky(_));
            if sticky || fragment.is_anchored() || fragment.is_fixed_position() {
                return true;
            }
            // Only the entry's ancestors can scroll it, and the root's scroll moves every entry.
            if step != id && Some(step) != root && fragment.clips_overflow() {
                return true;
            }
            current = fragment.parent;
        }
        false
    }

    /// The frame and complex flag that the walk gives `id`, found through its ancestors alone.
    fn frame_of(&self, id: FragmentId) -> Option<(BandFrame, bool)> {
        let root = self.fragments.root()?;
        let has_transforms = self.fragments.has_transforms();
        let mut chain: Vec<FragmentId> = Vec::new();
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
    fn visit_frames(&self, mut visit: impl FnMut(FragmentId, &Fragment, BandFrame) -> bool) {
        let mut walk = ClosureWalk { visit: &mut visit };
        self.visit_frames_where(&mut walk);
    }

    /// Call `walk` for every fragment, parents first, with the frame that it is in.
    #[inline(never)]
    fn visit_frames_where(&self, walk: &mut impl FrameWalk) {
        let Some(root) = self.fragments.root() else {
            return;
        };
        let mut stack: Vec<(FragmentId, BandFrame, bool)> = Vec::with_capacity(64);
        stack.push((root, self.root_frame(), false));
        self.visit_frames_with_stack(&mut stack, walk);
    }

    #[inline(never)]
    fn visit_frames_with_stack(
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
    fn is_near(&self, text: &Fragment, frame: BandFrame) -> bool {
        let height = height_with_overflow(text, &self.fragments);
        self.is_near_at(frame.y, height, frame.scroll, frame.band)
    }

    fn is_near_at(&self, y: f32, height: f32, scroll: f32, band: (f32, f32)) -> bool {
        let is_kept = |rows| intersects_range(y, height, rows);
        self.inline_eviction_disabled
            || self.inline_keep_extent.is_some_and(is_kept)
            || intersects_range(y - scroll, height, band)
    }

    /// The kept rows of a partial text, when `fragment` has only some of its lines.
    fn partial_lines(&self, id: FragmentId, fragment: &Fragment) -> Option<PartialLines> {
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
    fn record_evicted_fragment(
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
        let is_moving = self.frame_moves_at(id, frame, is_complex);
        cache.insert_entry(id, frame.y, is_complex, is_moving, &self.fragments);
        self.is_near_candidate(id, fragment, frame)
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
    fn is_near_candidate(&self, id: FragmentId, fragment: &Fragment, frame: BandFrame) -> bool {
        match self.partial_lines(id, fragment) {
            Some(partial) => self.partial_needs_reshape(partial, frame),
            None => self.is_near(fragment, frame),
        }
    }

    fn push_reshape_candidate(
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

    /// Walk the whole tree once for a new fragment tree, recording the evicted fragments and the
    /// candidates of the current view.
    #[inline(never)]
    fn collect_tree_evicted(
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
    fn collect_cached_candidates(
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

    fn reshape_band(&self, frame: BandFrame) -> (f32, f32) {
        let (keep, disabled) = (self.inline_keep_extent, self.inline_eviction_disabled);
        reshape_band_for(frame.band, keep, frame.scroll, disabled)
    }

    fn unrounded_content_size(&self, id: FragmentId) -> Option<PhysicalSize> {
        let fragment = self.fragments.get(id)?;
        let rect = self
            .round_backup
            .unrounded_rect(&self.fragments, id)
            .unwrap_or(fragment.border_rect);
        let (border, padding) = self.round_backup.unrounded_edges(id).unwrap_or((
            fragment.border(&self.fragments),
            fragment.padding(&self.fragments),
        ));
        let width = rect.width - border.left - border.right - padding.left - padding.right;
        let height = rect.height - border.top - border.bottom - padding.top - padding.bottom;
        Some(PhysicalSize {
            width: width.max(0.0),
            height: height.max(0.0),
        })
    }

    fn cumulative_origins(&self, id: FragmentId) -> (f32, f32, f32, f32) {
        let mut chain = Vec::new();
        let mut current = Some(id);
        while let Some(fragment_id) = current {
            let Some(fragment) = self.fragments.get(fragment_id) else {
                break;
            };
            chain.push(fragment_id);
            current = fragment.parent;
        }
        let (mut ux, mut uy, mut rx, mut ry) = (0.0, 0.0, 0.0, 0.0);
        for fragment_id in chain.into_iter().rev() {
            let Some(fragment) = self.fragments.get(fragment_id) else {
                continue;
            };
            let rect = self
                .round_backup
                .unrounded_rect(&self.fragments, fragment_id)
                .unwrap_or(fragment.border_rect);
            ux += rect.x;
            uy += rect.y;
            rx += fragment.border_rect.x;
            ry += fragment.border_rect.y;
        }
        (ux, uy, rx, ry)
    }

    /// Lay the evicted text of `id` out again, in the space it had. Its box stays as its container
    /// left it, which can have stretched it or moved the text in it.
    fn reshape_evicted_inline(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: FragmentId,
        abs_y: f32,
        band: (f32, f32),
    ) -> bool {
        let old_id = self.fragments.text_owner(id);
        let Some(fragment) = self.fragments.get(old_id).copied() else {
            return false;
        };
        self.shaped_view = None;
        self.evicted_inlines = None;
        let backup = &self.round_backup;
        let mut rect = backup
            .unrounded_rect(&self.fragments, old_id)
            .unwrap_or(fragment.border_rect);
        let edges = backup.unrounded_edges(old_id);
        let parent_origin = fragment.parent.map_or((0.0, 0.0, 0.0, 0.0), |parent| {
            self.cumulative_origins(parent)
        });
        // A sticky box keeps its lines in a child, which holds the space they were laid out in.
        let layout_id = match self.fragments.evicted_layout(old_id) {
            Some(_) => old_id,
            None => self.fragments.text_fragment(old_id).unwrap_or(old_id),
        };
        let layout = self.fragments.evicted_layout(layout_id);
        let shift = self.fragments.evicted_shift(layout_id).unwrap_or_default();
        let space = layout.map(|layout| ConstraintSpace::clone(&layout.space));
        let Some(mut space) = space.or_else(|| self.space_of_cut_text(doc, old_id)) else {
            return false;
        };
        let Some(box_id) = self.evicted_text_box(fragment.box_id) else {
            return false;
        };
        let writing_mode = space.writing_mode;
        space.keep_inline_band = (
            band.0.min(abs_y - 1.0),
            band.1.max(abs_y + rect.height + 1.0),
        );
        space.abs_block_y = abs_y;
        self.forget_places_around(old_id);
        let before = self.fragments.mark();
        let (new_id, _) = self.lay_out_alone(doc, text, box_id, &space);
        // A box that is not there gives an empty fragment, which must not replace lines.
        let had_lines = matches!(
            fragment.payload(),
            FragmentPayload::EvictedInline { line_count } if line_count > 0
        );
        if had_lines && self.is_empty_fragment(new_id) {
            self.fragments.drop_stand_ins(&before);
            self.fragments.release();
            return false;
        }
        if box_id != fragment.box_id {
            if let Some(slot) = self.fragments.get_mut(old_id) {
                slot.box_id = box_id;
            }
        }
        // Where columns cut their text depends on its lines, and so does their height.
        // Evicted text has the height of its lines already.
        let is_columns = matches!(fragment.payload(), FragmentPayload::Columns(_));
        if let Some(new) = self.fragments.get(new_id).filter(|_| is_columns) {
            (rect.width, rect.height) = (new.border_rect.width, new.border_rect.height);
        }
        self.fragments.shift_content(new_id, shift);
        self.fragments.replace_fragment_content(old_id, new_id);
        self.fragments.drop_stand_ins(&before);
        self.fragments.release();
        self.trim_giant_inline(old_id, abs_y, band, rect.height, writing_mode);
        self.fragments
            .lined_fragments_since(&before, old_id, &mut self.shaped_text);
        if is_columns {
            self.far_state = None;
        }
        if let Some((border, padding)) = edges {
            self.fragments.set_border(old_id, border);
            self.fragments.set_padding(old_id, padding);
        }
        round_grid::round_subtree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(round_grid::LAYOUT_UNIT),
            &mut self.round_backup,
            old_id,
            rect,
            parent_origin,
        );
        self.forget_places_around(old_id);
        self.release_prepared_inlines();
        text.shaper.release_spare();
        true
    }

    /// The outermost freed block that holds `node`, if any.
    fn freed_ancestor(&self, doc: &Document, node: NodeId) -> Option<FragmentId> {
        let mut found = None;
        let mut current = Some(node);
        while let Some(id) = current {
            let block = self
                .fragments
                .fragments_for_node(id)
                .iter()
                .copied()
                .find(|&frag| self.fragments.is_freed_block(frag));
            if block.is_some() {
                found = block;
            }
            current = wave_dom::flat_tree::flat_parent(doc, id);
        }
        found
    }

    /// Whether a changed child list is inside a freed block, which in-place layout cannot lay out
    /// around. A dirty text in a freed block is laid out with its block.
    fn edits_touch_freed(
        &self,
        doc: &Document,
        changes: &[wave_dom::child_changes::ChildChange],
    ) -> bool {
        changes
            .iter()
            .any(|change| self.freed_ancestor(doc, change.parent).is_some())
    }

    /// Lay out the freed blocks that hold `node`, outermost first. A block above a freed one has
    /// its own answers, so those below `node` only count if it has no box.
    pub fn ensure_block_materialized(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
    ) -> bool {
        if !self.fragments.has_freed_blocks() {
            return false;
        }
        let mut live = false;
        for &id in self.fragments.fragments_for_node(node) {
            let Some(fragment) = self.fragments.get(id) else {
                live = false;
                break;
            };
            if fragment.is_freed_block() {
                live = false;
                break;
            }
            live = true;
        }
        if live {
            return false;
        }
        let mut blocks = Vec::new();
        let mut current = Some(node);
        while let Some(id) = current {
            self.push_freed_blocks_at(id, &mut blocks);
            current = wave_dom::flat_tree::flat_parent(doc, id);
        }
        blocks.reverse();
        let has_box = !self.fragments.fragments_for_node(node).is_empty();
        let mut stack: Vec<NodeId> = (!has_box).then_some(node).into_iter().collect();
        while let Some(id) = stack.pop() {
            self.push_freed_blocks_at(id, &mut blocks);
            wave_dom::flat_tree::for_each_flat_child(doc, id, |child| stack.push(child));
        }
        let mut changed = false;
        for block in blocks {
            if self.fragments.is_freed_block(block) {
                changed |= self.materialize_freed_block(doc, text, block);
            }
        }
        changed
    }

    fn push_freed_blocks_at(&self, node: NodeId, out: &mut Vec<FragmentId>) {
        for &id in self.fragments.fragments_for_node(node) {
            if self.fragments.is_freed_block(id) {
                out.push(id);
            }
        }
    }

    pub fn has_freed_blocks(&self) -> bool {
        self.fragments.has_freed_blocks()
    }

    /// Lay out every freed block on the page, for reads that walk the whole fragment tree.
    pub fn ensure_all_blocks_materialized(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
    ) -> bool {
        if !self.fragments.has_freed_blocks() {
            return false;
        }
        let blocks: Vec<FragmentId> = self.fragments.freed_blocks.keys().copied().collect();
        let mut changed = false;
        for block in blocks {
            // Readers shape the text that they need, so that of the page never has to be here.
            self.evict_far_text();
            if self.fragments.is_freed_block(block) {
                changed |= self.materialize_freed_block(doc, text, block);
                self.fragments.thawed_blocks.clear();
            }
        }
        changed
    }

    /// Lay out every freed block whose box meets the band that this view keeps.
    fn materialize_freed_in_band(&mut self, doc: &Document, text: &mut TextContext) -> bool {
        if self.fragments.freed_blocks.is_empty() {
            return false;
        }
        struct NearFreed<'a> {
            engine: &'a LayoutEngine,
            near: Vec<FragmentId>,
        }
        impl FrameWalk for NearFreed<'_> {
            fn visit(
                &mut self,
                id: FragmentId,
                fragment: &Fragment,
                frame: BandFrame,
                _: bool,
            ) -> bool {
                if !fragment.is_freed_block() {
                    return true;
                }
                let ink = fragment.ink_overflow(&self.engine.fragments);
                let height = ink.height.max(fragment.border_rect.height);
                let engine = self.engine;
                if engine.is_near_at(frame.y + ink.y, height, frame.scroll, frame.band) {
                    self.near.push(id);
                }
                true
            }

            fn descend(&mut self, _: FragmentId) -> bool {
                true
            }
        }
        let mut walk = NearFreed {
            engine: self,
            near: Vec::new(),
        };
        self.visit_frames_where(&mut walk);
        let mut changed = false;
        for id in walk.near {
            changed |= self.materialize_freed_block(doc, text, id);
        }
        changed
    }

    /// Lay out the children of a freed block in the space it had, and move them into its fragment.
    fn materialize_freed_block(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        block: FragmentId,
    ) -> bool {
        let mut sizes = self.fragments.take_freed_inline_sizes(block);
        let Some(record) = self.fragments.freed_block(block).cloned() else {
            return false;
        };
        let Some(old) = self.fragments.get(block).copied() else {
            return false;
        };
        let box_id = old.box_id;
        let abs_y = self.cumulative_origins(block).1;
        let backup = &self.round_backup;
        let rect = backup
            .unrounded_rect(&self.fragments, block)
            .unwrap_or(old.border_rect);
        let edges = backup.unrounded_edges(block);
        let parent_origin = old.parent.map_or((0.0, 0.0, 0.0, 0.0), |parent| {
            self.cumulative_origins(parent)
        });
        let mut space = ConstraintSpace {
            top_strut: record.top_strut,
            abs_block_y: abs_y,
            ..ConstraintSpace::clone(&record.space)
        };
        space.set_fragmentainer_offset(record.offset);
        // The margin above the block counts again for its children, so they can start below it.
        let reach = rect.height + record.top_strut.sum().abs() + 1.0;
        let band = space.keep_inline_band;
        space.keep_inline_band = (band.0.min(abs_y - reach), band.1.max(abs_y + reach));
        let before = self.fragments.mark();
        let (new_id, is_complete) = self.lay_out_with_sizes(doc, text, box_id, &space, &mut sizes);
        if !is_complete || self.fragments.get(new_id).is_none() {
            self.fragments.rollback(before);
            self.fragments.put_freed_inline_sizes(block, sizes);
            return false;
        }
        debug_assert_eq!(
            self.fragments.get(new_id).map(Fragment::border_size),
            Some(record.border_size)
        );
        debug_assert_eq!(
            self.fragments
                .get(new_id)
                .and_then(Fragment::first_baseline),
            record.first_baseline
        );
        debug_assert_eq!(
            self.fragments.get(new_id).and_then(Fragment::last_baseline),
            record.last_baseline
        );
        self.fragments.put_freed_inline_sizes(block, sizes);
        self.fragments.remove_freed_block(block);
        self.fragments.replace_fragment_content(block, new_id);
        self.fragments
            .lined_fragments_since(&before, block, &mut self.shaped_text);
        if let Some((border, padding)) = edges {
            self.fragments.set_border(block, border);
            self.fragments.set_padding(block, padding);
        }
        round_grid::round_subtree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(round_grid::LAYOUT_UNIT),
            &mut self.round_backup,
            block,
            rect,
            parent_origin,
        );
        self.cache.forget_layout(box_id);
        self.places.take();
        true
    }

    /// The box to lay evicted text out with.
    fn evicted_text_box(&self, box_id: BoxId) -> Option<BoxId> {
        self.boxes.get(box_id).map(|_| box_id)
    }

    /// Whether `id` is the fragment of a box that was not there: no payload, lines or children.
    fn is_empty_fragment(&self, id: FragmentId) -> bool {
        let Some(fragment) = self.fragments.get(id) else {
            return true;
        };
        matches!(fragment.payload(), FragmentPayload::None)
            && fragment.first_child.is_none()
            && self.fragments.lines_for(fragment).is_empty()
    }

    /// Keep only the lines near the screen of a giant inline root whose box starts near it, so a
    /// tall paragraph does not hold every line of its text.
    fn trim_giant_inline(
        &mut self,
        id: FragmentId,
        abs_y: f32,
        band: (f32, f32),
        height: f32,
        mode: WritingMode,
    ) {
        if self.inline_eviction_disabled {
            self.fragments.set_partial_lines(id, None);
            return;
        }
        let vh = self.last_viewport.1.max(1.0);
        let is_giant = !mode.is_vertical()
            && height > GIANT_MIN_VIEWPORTS * vh
            && self.fragments.evicted_layout(id).is_some()
            && self.outermost_columns(id).is_none();
        let line_count = if is_giant {
            self.fragments
                .get(id)
                .map_or(0, |fragment| self.fragments.lines_for(fragment).len())
        } else {
            0
        };
        if line_count <= GIANT_MIN_LINES {
            self.fragments.set_partial_lines(id, None);
            return;
        }
        let margin = 0.5 * vh;
        let keep_band = (band.0 - abs_y - margin, band.1 - abs_y + margin);
        match self.fragments.trim_lines_to_band(id, keep_band) {
            Some(partial) => self.fragments.set_partial_lines(id, Some(partial)),
            None => self.fragments.set_partial_lines(id, None),
        }
    }

    /// Drop shaped content that a layout outside a pass kept for reuse.
    fn release_prepared_inlines(&mut self) {
        self.cache.prepared.end_pass();
    }

    /// Give back spare room in the layout tables and scratch maps after a pass.
    fn shrink_layout_scratch(&mut self) {
        self.fragments.shrink_to_fit();
        self.boxes.shrink_to_fit();
        self.first_line_sources.shrink_to_fit();
        self.scroll_by_node.shrink_to_fit();
        self.auto_skipped.shrink_to_fit();
        self.auto_skipped_applied.shrink_to_fit();
        self.auto_sizes.shrink_to_fit();
        self.auto_forced.shrink_to_fit();
        self.auto_scratch.shrink_to_fit();
        self.auto_band.shrink();
        if let Some(cache) = self.evicted_inlines.as_mut() {
            cache.shrink();
        }
    }

    /// Where the fragments are. Finding out takes one walk through the page, and what it finds
    /// holds until the next layout.
    pub(crate) fn places(&self) -> &Places {
        let make = || Places::of(&self.fragments, Some(&self.boxes));
        self.places.get_or_init(make)
    }

    /// To call before and after the text in `id` is laid out again. The box of the text stays where
    /// it is, so only the boxes in it have new fragments, and most text has none.
    fn forget_places_around(&mut self, id: FragmentId) {
        if self.fragments.children(id).next().is_some() {
            self.places.take();
        }
    }

    /// Do something for a box of the last layout, with what that layout had. It changes nothing for
    /// the other boxes, so the cached layouts stay as they are.
    fn rerun<R>(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        run: impl FnOnce(&mut LayoutCtx<'_>) -> R,
    ) -> R {
        self.shaped_view = None;
        self.evicted_inlines = None;
        let mut ctx = LayoutCtx::new(
            Some(doc),
            &self.boxes,
            text,
            &mut self.fragments,
            &mut self.cache,
        );
        ctx.first_line_sources = std::mem::take(&mut self.first_line_sources);
        ctx.is_rerun = true;
        ctx.suppress_cache = true;
        ctx.cache_enabled = false;
        ctx.has_cell_rows = self.round_grid.is_some();
        let result = run(&mut ctx);
        self.first_line_sources = ctx.first_line_sources;
        result
    }

    /// Lay out one box in a space that it had, and tell whether that is all of it. It is not if the
    /// box left a positioned box or a float to those around it.
    fn lay_out_alone(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: BoxId,
        space: &ConstraintSpace,
    ) -> (FragmentId, bool) {
        self.lay_out_with_sizes(doc, text, id, space, &mut Box::default())
    }

    /// `lay_out_alone` for a freed block that recorded the `sizes` of its texts.
    fn lay_out_with_sizes(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: BoxId,
        space: &ConstraintSpace,
        sizes: &mut Box<[fc::text_sizes::InlineSize]>,
    ) -> (FragmentId, bool) {
        self.rerun(doc, text, |ctx| {
            ctx.text_sizes = std::mem::take(sizes);
            let mut exclusions = ExclusionSpace::new();
            let fragment = ctx.layout_child(id, space, &mut exclusions);
            *sizes = std::mem::take(&mut ctx.text_sizes);
            let is_complete = ctx.oof_candidates.is_empty() && exclusions.is_empty();
            (fragment, is_complete)
        })
    }

    /// The space for a part of text that a cut left without one. It is as wide as the part, which
    /// is as wide as the text was before the cut.
    fn space_of_cut_text(&self, doc: &Document, id: FragmentId) -> Option<ConstraintSpace> {
        let style = self.boxes.style(self.fragments.get(id)?.box_id)?;
        let size = self.unrounded_content_size(id)?;
        let (mode, direction) = (style.writing_mode, style.direction);
        let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
        let mut space =
            ConstraintSpace::for_viewport(size.width, size.height, mode, direction, quirks);
        space.used_inline = Some(size.to_logical(mode).inline);
        Some(space)
    }

    /// Number of cached subtree hits in the latest layout pass.
    pub fn last_cache_hits(&self) -> u32 {
        self.cache_hits
    }

    /// Number of clean-subtree cache misses in the latest layout pass.
    pub fn last_cache_misses(&self) -> u32 {
        self.cache_misses
    }

    /// Current box tree produced by the latest layout pass.
    pub fn boxes(&self) -> &BoxTree {
        &self.boxes
    }

    /// Current fragment tree produced by the latest layout pass.
    pub fn fragments(&self) -> &FragmentTree {
        &self.fragments
    }

    /// Take the fragments whose insides changed since the last call, or `None` when any may have.
    /// Only the screen's paint cache may call this, because a second reader would miss changes.
    pub fn take_paint_stale(&mut self) -> Option<Vec<FragmentId>> {
        self.fragments.paint_stale.replace(Vec::new())
    }

    /// Current scroll state used for geometry queries and hit-testing.
    pub fn scroll(&self) -> &ScrollState {
        &self.scroll
    }

    /// Mutable scroll state.
    pub fn scroll_mut(&mut self) -> &mut ScrollState {
        &mut self.scroll
    }

    /// Viewport-space bounding client rect for a DOM node.
    pub fn bounding_client_rect(&self, node: NodeId) -> Option<PhysicalRect> {
        let _calcs = self.calcs.enter();
        query::bounding_client_rect(&self.fragments, node, &self.scroll)
    }

    /// Topmost hit-test result at a viewport point.
    pub fn hit_test(&self, hit_point: PhysicalPoint) -> Option<query::HitTestResult> {
        let _calcs = self.calcs.enter();
        self.hit_candidates(hit_point).next()
    }

    /// All hit-test results at a viewport point, topmost first.
    pub fn hit_test_stack(&self, hit_point: PhysicalPoint) -> Vec<query::HitTestResult> {
        let _calcs = self.calcs.enter();
        self.hit_candidates(hit_point).collect()
    }

    /// The caller can reject a clipped hit and keep searching without
    /// testing geometry behind the first accepted candidate.
    pub fn hit_candidates(
        &self,
        hit_point: PhysicalPoint,
    ) -> impl Iterator<Item = query::HitTestResult> + '_ {
        let boxes = Some(&self.boxes);
        query::hit_candidates(&self.fragments, boxes, hit_point, &self.scroll).map(|mut hit| {
            let Some(fragment) = self.fragments.get(hit.fragment_id) else {
                return hit;
            };
            if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }) {
                if let Some(node) = self.evicted_inline_hit_node(fragment.box_id) {
                    hit.node_id = Some(node);
                }
            }
            if hit.node_id.is_none() {
                hit.node_id = self.pseudo_hit_node(fragment.box_id);
            }
            hit
        })
    }

    /// Pseudo-element boxes have no DOM node, so a hit on one, or on an anonymous box inside
    /// it, targets the element that generated it, even when that element is `display: contents`.
    fn pseudo_hit_node(&self, box_id: BoxId) -> Option<NodeId> {
        Some(self.enclosing_pseudo_box(box_id)?.origin)
    }

    /// The pseudo-element a hit landed in. The hit's own node is the originating element, so
    /// this is the only way to tell `::before` or `::after` from the element itself.
    pub fn hit_pseudo(&self, hit: query::HitTestResult) -> Option<PseudoElement> {
        let _calcs = self.calcs.enter();
        let fragment = self.fragments.get(hit.fragment_id)?;
        Some(self.enclosing_pseudo_box(fragment.box_id)?.pseudo)
    }

    fn enclosing_pseudo_box(&self, box_id: BoxId) -> Option<PseudoSource> {
        let mut current = Some(box_id);
        while let Some(id) = current {
            if let Some(source) = self.boxes.pseudo_box(id) {
                return Some(source);
            }
            let box_node = self.boxes.get(id)?;
            if box_node.node_id.is_some() {
                return None;
            }
            current = box_node.parent;
        }
        None
    }

    fn evicted_inline_hit_node(&self, box_id: BoxId) -> Option<NodeId> {
        let mut stack = vec![box_id];
        let mut fallback = None;
        while let Some(id) = stack.pop() {
            if let Some(box_node) = self.boxes.get(id) {
                if box_node.kind == BoxKind::Text {
                    if let Some(node) = box_node.node_id {
                        return Some(node);
                    }
                }
                if fallback.is_none() {
                    fallback = box_node.node_id;
                }
            }
            stack.extend(self.boxes.children(id));
        }
        fallback
    }

    /// Text node and UTF-16 caret offset under a viewport point.
    pub fn caret_from_point(
        &self,
        doc: &Document,
        hit_point: PhysicalPoint,
    ) -> Option<(NodeId, usize)> {
        self.with_view(doc, |view| view.caret_from_point(doc, hit_point))
    }

    /// Viewport-space client rects for a DOM node.
    pub fn client_rects(&self, node: NodeId) -> Vec<PhysicalRect> {
        let _calcs = self.calcs.enter();
        query::client_rects(&self.fragments, node, &self.scroll)
    }

    /// Layout offset metrics for a DOM node.
    pub fn offset_metrics(&self, node: NodeId) -> Option<query::OffsetMetrics> {
        let _calcs = self.calcs.enter();
        query::offset_metrics(&self.fragments, node)
    }

    /// Scroll metrics for a DOM node under the current scroll state.
    pub fn scroll_metrics(&self, node: NodeId) -> Option<query::ScrollMetrics> {
        let _calcs = self.calcs.enter();
        query::scroll_metrics(&self.fragments, node, &self.scroll)
    }

    /// Release transient layout scratch storage.
    pub fn release_scratch(&mut self) {
        self.cache.clear();
        self.round_backup.clear();
        self.places.take();
        self.fragments.invalidate_child_index();
    }
}

#[cfg(test)]
mod tests;
