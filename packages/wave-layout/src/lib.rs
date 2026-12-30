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
mod pass_tests;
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

mod auto_visibility;
mod band;
mod bits;
mod engine;
mod evict;
mod freed_blocks;
mod pass;
mod print_eviction;
mod reshape;

use std::cell::OnceCell;
use std::collections::HashMap;
use std::mem::size_of;
use std::num::NonZeroU32;

use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::NodeId;

use crate::box_tree::BoxTree;
use crate::fc::inline::first_line::FirstLineSource;
use crate::fragment::{Fragment, FragmentTree, LayoutCache};
use crate::geometry::PhysicalPoint;
use crate::query::{Places, ScrollState};

use auto_visibility::AutoBandCache;
use band::{BandFrame, FrameWalk};
use bits::DenseBits;
use evict::{EvictedInlines, TextView};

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
    /// Closed `<details>` elements whose content the boxes lay out after a geometry read.
    details_opened: FxHashSet<NodeId>,
    details_keep: bool,
    /// Whether `auto_skipped` differs from `auto_skipped_applied`.
    auto_pending: bool,
    /// Reusable buffer for `compute_auto_skipped`.
    auto_scratch: FxHashSet<NodeId>,
    /// Reused answers of the auto-visibility band test for one scroll state.
    auto_band: AutoBandCache,
    laid_out_with: Option<restyle::LayoutInputs>,
    text_left: usize,
    /// Bytes of lines in the largest block that a read laid out again since the last drop.
    largest_thaw: usize,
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

#[cfg(test)]
thread_local! {
    /// The boxes and fragments of the last layout that were there while new boxes were built. Both
    /// trees of a page at once are what a load needs the most memory for.
    static KEPT_FOR_BUILD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Set by a test to make the next layout pass panic part way through.
    static PANIC_IN_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn intersects_range(y: f32, height: f32, range: (f32, f32)) -> bool {
    y + height >= range.0 && y <= range.1
}

fn height_with_overflow(fragment: &Fragment, fragments: &FragmentTree) -> f32 {
    let overflow = fragment.scroll_overflow(fragments).height;
    fragment.border_rect.height.max(overflow)
}

/// Resolve the face for `ch` in a box style, as inline layout does.
pub fn resolve_style_font(
    fonts: &wave_text::fonts::FontRegistry,
    style: &crate::style_extract::BoxStyle,
    ch: char,
) -> Option<wave_text::fonts::FontId> {
    crate::fc::inline::resolve_style_font(fonts, style, Some(ch)).map(|resolved| resolved.id)
}

#[cfg(test)]
mod tests;
