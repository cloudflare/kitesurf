// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

mod float_index;

use std::cell::Cell;
use std::hash::Hasher;
use std::rc::Rc;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::{Document, NodeId};

use self::float_index::{FloatIndex, block_end};
use crate::{BoxId, FragmentId};
use crate::geometry::{
    Direction, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalRect, PhysicalSize,
    WritingMode,
};

/// Collapsed margin state: max positive plus min negative margin.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MarginStrut {
    pub positive: f32,
    pub negative: f32,
    /// Largest default start margin folded into the strut.
    pub quirky: f32,
    pub ignores_quirky: bool,
}

impl MarginStrut {
    /// Fold one margin into the collapsed result.
    pub fn append(&mut self, margin: f32) {
        if margin >= 0.0 {
            self.positive = self.positive.max(margin);
        } else {
            self.negative = self.negative.min(margin);
        }
    }
    /// Fold one default margin into the quirky part of the strut.
    pub fn append_quirky(&mut self, margin: f32) {
        self.quirky = self.quirky.max(margin);
    }
    /// Fold another strut into this one.
    pub fn combine(&mut self, other: Self) {
        *self = self.with(other);
    }
    /// Return the collapsed margin value.
    pub fn sum(self) -> f32 {
        self.positive.max(if self.ignores_quirky {
            0.0
        } else {
            self.quirky
        }) + self.negative
    }
    /// Return whether the strut has no margin.
    pub fn is_empty(self) -> bool {
        self.positive == 0.0 && self.negative == 0.0 && self.quirky == 0.0
    }
    /// A strut that holds one margin.
    pub fn of(margin: f32) -> Self {
        let mut strut = Self::default();
        strut.append(margin);
        strut
    }
    /// The strut's values as bits, for comparing margins bit by bit.
    pub fn bits(self) -> ([u32; 3], bool) {
        let values = [self.positive, self.negative, self.quirky];
        (values.map(f32::to_bits), self.ignores_quirky)
    }
    /// Fold another strut into this one, returning the result.
    pub fn with(self, other: Self) -> Self {
        Self {
            positive: self.positive.max(other.positive),
            negative: self.negative.min(other.negative),
            quirky: self.quirky.max(other.quirky),
            ignores_quirky: self.ignores_quirky || other.ignores_quirky,
        }
    }
    /// Fold the start margin of a child into the strut.
    pub fn append_start(&mut self, doc: &Document, node: Option<NodeId>, margin: f32) {
        self.append_edge(doc, node, false, margin);
    }
    /// Fold the end margin of a child into the strut.
    pub fn append_end(&mut self, doc: &Document, node: Option<NodeId>, margin: f32) {
        self.append_edge(doc, node, true, margin);
    }
    fn append_edge(&mut self, doc: &Document, node: Option<NodeId>, end: bool, margin: f32) {
        if self.ignores_quirky && node.is_some_and(|node| doc.has_default_margin(node, end)) {
            self.quirky = self.quirky.max(margin);
        } else {
            self.append(margin);
        }
    }
}

/// Side of the block formatting context a float excludes inline space from.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FloatBandSide {
    Left,
    Right,
}

/// Float exclusion rectangle in BFC-relative logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatExclusion {
    pub rect: LogicalRect,
    pub side: FloatBandSide,
}

/// Cached band and the vertical window where it still holds.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CachedBand {
    valid_start: f32,
    valid_end: f32,
    own_start: f32,
    own_end: f32,
    avail_start: f32,
    avail_end: f32,
    epoch: u32,
}

impl CachedBand {
    /// Return the cached band and window end when the query lies inside them.
    pub(crate) fn hit(
        &self,
        epoch: u32,
        offset: f32,
        height: f32,
        own_band: (f32, f32),
    ) -> Option<((f32, f32), f32)> {
        if self.epoch != epoch || epoch == 0 || !(height > 0.0) {
            return None;
        }
        if self.own_start.to_bits() != own_band.0.to_bits()
            || self.own_end.to_bits() != own_band.1.to_bits()
        {
            return None;
        }
        let end = offset + height;
        if offset >= self.valid_start && end > offset && end <= self.valid_end {
            return Some(((self.avail_start, self.avail_end), self.valid_end));
        }
        None
    }
    pub(crate) fn store(
        &mut self,
        epoch: u32,
        offset: f32,
        own_band: (f32, f32),
        band: (f32, f32),
        valid_end: f32,
    ) {
        *self = Self {
            valid_start: offset,
            valid_end,
            own_start: own_band.0,
            own_end: own_band.1,
            avail_start: band.0,
            avail_end: band.1,
            epoch,
        };
    }
}

/// Float shelf tracker threaded down and returned up through layout.
#[derive(Clone, Debug)]
pub struct ExclusionSpace {
    floats: FloatIndex,
    /// Floats from this index on sit in blocks whose top margins can still collapse and move them.
    open_from: usize,
    /// The collapsed margin the positions of those floats already count.
    open_margin: f32,
    /// Greatest block start of all tracked floats.
    max_block_start: f32,
    /// Greatest block start of the floats before `open_from`.
    closed_max_block_start: f32,
    /// Greatest block start of the floats from `open_from` on.
    open_max_block_start: f32,
    /// Where offsets in the mirrored view start, counting back from there. It lies past the
    /// context's end edge when the mirrored block overflows it.
    mirror: Option<f32>,
    pub(crate) epoch: u32,
    cached_band: Cell<CachedBand>,
}

impl PartialEq for ExclusionSpace {
    fn eq(&self, other: &Self) -> bool {
        self.floats == other.floats
            && self.open_from == other.open_from
            && self.open_margin == other.open_margin
            && self.max_block_start == other.max_block_start
            && self.closed_max_block_start == other.closed_max_block_start
            && self.open_max_block_start == other.open_max_block_start
            && self.mirror == other.mirror
    }
}

/// The state of an [`ExclusionSpace`] before some floats were added.
#[derive(Clone, Copy, Debug)]
pub struct ExclusionSnapshot {
    len: usize,
    open_from: usize,
    open_margin: f32,
    max_block_start: f32,
    closed_max_block_start: f32,
    open_max_block_start: f32,
}

impl Default for ExclusionSpace {
    fn default() -> Self {
        Self {
            floats: FloatIndex::default(),
            open_from: 0,
            open_margin: 0.0,
            max_block_start: f32::NEG_INFINITY,
            closed_max_block_start: f32::NEG_INFINITY,
            open_max_block_start: f32::NEG_INFINITY,
            mirror: None,
            epoch: 1,
            cached_band: Cell::new(CachedBand::default()),
        }
    }
}

impl ExclusionSpace {
    fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
            self.cached_band.set(CachedBand::default());
        }
    }
    /// Create an empty exclusion space.
    pub fn new() -> Self {
        Self::default()
    }
    /// Return whether no floats have been added.
    pub fn is_empty(&self) -> bool {
        self.floats.len() == 0
    }
    /// Whether every float ends at or above `offset` and stays there, so that none of them can
    /// touch a box that starts at `offset`.
    pub fn ends_above(&self, offset: f32) -> bool {
        self.is_empty()
            || (self.open_from == self.floats.len() && self.max_float_block_end() <= offset)
    }
    /// Return the number of tracked floats.
    pub fn len(&self) -> usize {
        self.floats.len()
    }
    /// Switch callers between offsets from the context's own start edge and from the opposite one.
    /// Floats stay stored from the start edge, so nested direction changes add no rounding error.
    pub fn toggle_mirror(&mut self, axis: f32) {
        self.mirror = match self.mirror {
            Some(_) => None,
            None => Some(axis),
        };
        self.bump_epoch();
    }
    pub(crate) fn is_mirrored(&self) -> bool {
        self.mirror.is_some()
    }
    pub(crate) fn mirror_axis(&self) -> Option<f32> {
        self.mirror
    }
    /// Whether no margin can move any of the floats any more. This also holds for an empty space,
    /// which has none to move.
    pub(crate) fn is_settled(&self) -> bool {
        self.open_from == self.floats.len()
    }
    /// The floats after the first `count`, as they are stored. They count from the start edge of
    /// the context in either view.
    pub(crate) fn floats_from(&self, count: usize) -> &[FloatExclusion] {
        self.floats.as_slice().get(count..).unwrap_or(&[])
    }
    /// Add `floats` that another space stored, moved by `shift`. Their places are final, as those
    /// of the floats that `add_float` records.
    pub(crate) fn add_settled(&mut self, floats: &[FloatExclusion], shift: f32) {
        let mirror = self.mirror.take();
        for mut float in floats.iter().copied() {
            float.rect.origin.block += shift;
            self.add_float(float);
        }
        self.mirror = mirror;
    }
    fn unmirror_float(&self, mut exclusion: FloatExclusion) -> FloatExclusion {
        if let Some(axis) = self.mirror {
            let rect = &mut exclusion.rect;
            rect.origin.inline = axis - rect.origin.inline - rect.size.inline;
            exclusion.side = match exclusion.side {
                FloatBandSide::Left => FloatBandSide::Right,
                FloatBandSide::Right => FloatBandSide::Left,
            };
        }
        exclusion
    }
    fn unmirror_sides(&self, left: bool, right: bool) -> (bool, bool) {
        if self.is_mirrored() {
            (right, left)
        } else {
            (left, right)
        }
    }
    /// Record one float exclusion.
    pub fn add_float(&mut self, exclusion: FloatExclusion) {
        let exclusion = self.unmirror_float(exclusion);
        self.floats.push(exclusion);
        self.bump_epoch();
        self.open_from = self.floats.len();
        self.closed_max_block_start = self.max_block_start.max(exclusion.rect.origin.block);
        self.max_block_start = self.closed_max_block_start;
        self.open_max_block_start = f32::NEG_INFINITY;
    }
    /// Record a float that a later margin can still move, placed with `margin` counted.
    pub fn add_open_float(&mut self, exclusion: FloatExclusion, margin: f32) {
        self.move_open_floats(margin);
        let exclusion = self.unmirror_float(exclusion);
        self.floats.push(exclusion);
        self.bump_epoch();
        self.open_max_block_start = self.open_max_block_start.max(exclusion.rect.origin.block);
        self.max_block_start = self.closed_max_block_start.max(self.open_max_block_start);
    }
    /// Fix the open floats in place now that `margin` is final. Returns whether any moved.
    pub fn settle(&mut self, margin: f32) -> bool {
        let moved = self.open_from < self.floats.len() && margin != self.open_margin;
        self.move_open_floats(margin);
        self.open_from = self.floats.len();
        self.closed_max_block_start = self.max_block_start;
        self.open_max_block_start = f32::NEG_INFINITY;
        moved
    }
    /// Remember the floats tracked so far, to return to them with [`Self::restore`].
    pub fn snapshot(&self) -> ExclusionSnapshot {
        ExclusionSnapshot {
            len: self.floats.len(),
            open_from: self.open_from,
            open_margin: self.open_margin,
            max_block_start: self.max_block_start,
            closed_max_block_start: self.closed_max_block_start,
            open_max_block_start: self.open_max_block_start,
        }
    }
    /// Forget the floats added since `snapshot`. None may have moved in the meantime.
    pub fn restore(&mut self, snapshot: ExclusionSnapshot) {
        if snapshot.len < self.floats.len() {
            self.bump_epoch();
        }
        self.floats.truncate(snapshot.len);
        self.open_from = snapshot.open_from;
        self.open_margin = snapshot.open_margin;
        self.max_block_start = snapshot.max_block_start;
        self.closed_max_block_start = snapshot.closed_max_block_start;
        self.open_max_block_start = snapshot.open_max_block_start;
    }
    /// The nearest block end of a float below `offset`.
    pub fn next_float_end(&self, offset: f32) -> Option<f32> {
        self.floats
            .candidates(offset, f32::INFINITY)
            .map(block_end)
            .filter(|&end| end > offset)
            .reduce(f32::min)
    }
    /// Whether clearing the given sides clears a float that is still open.
    pub fn clears_open_float(&self, clear_left: bool, clear_right: bool) -> bool {
        self.clears_open_float_before(clear_left, clear_right, self.floats.len())
    }
    /// Move the open floats to where they sit if their block's top margin sums to `margin`.
    pub fn move_open_floats(&mut self, margin: f32) {
        let delta = margin - self.open_margin;
        if delta != 0.0 && self.open_from < self.floats.len() {
            self.bump_epoch();
        }
        self.floats.shift(self.open_from, delta);
        self.open_max_block_start += delta;
        self.max_block_start = self.closed_max_block_start.max(self.open_max_block_start);
        self.open_margin = margin;
    }
    /// Return the free part of `within` across `[block_start, block_start + block_size)`. A box
    /// with a negative margin reaches past the edges of its context, and only floats narrow it.
    pub fn available_band(
        &self,
        block_start: f32,
        block_size: f32,
        within: (f32, f32),
    ) -> (f32, f32) {
        self.band_with_window(block_start, block_size, within).0
    }
    /// Return the band and the block end of the window where it still holds.
    pub(crate) fn band_with_window(
        &self,
        block_start: f32,
        block_size: f32,
        within: (f32, f32),
    ) -> ((f32, f32), f32) {
        let epoch = self.epoch;
        if let Some(hit) = self
            .cached_band
            .get()
            .hit(epoch, block_start, block_size, within)
        {
            return hit;
        }
        let ((inline_start, inline_end), win_end) =
            self.band_edges_with_window(block_start, block_size, within);
        let band = clamp_band(inline_start, inline_end, within);
        let band_end = block_start + block_size;
        if block_size > 0.0 && band_end > block_start && win_end > band_end {
            let mut cached = self.cached_band.get();
            cached.store(epoch, block_start, within, band, win_end);
            self.cached_band.set(cached);
        }
        (band, win_end)
    }
    /// The edges of that band. The end is before the start where floats of both sides overlap.
    pub(crate) fn band_edges(
        &self,
        block_start: f32,
        block_size: f32,
        within: (f32, f32),
    ) -> (f32, f32) {
        self.band_edges_with_window(block_start, block_size, within)
            .0
    }
    fn band_edges_with_window(
        &self,
        block_start: f32,
        block_size: f32,
        within: (f32, f32),
    ) -> ((f32, f32), f32) {
        let (from, to) = (within.0, within.1.max(within.0));
        let band_end = block_start + block_size;
        let (mut inline_start, mut inline_end) = (from, to);
        let mut win_end = f32::INFINITY;
        for exclusion in self.floats.candidates(block_start, band_end) {
            if !overlaps_band(exclusion, block_start, band_end) {
                continue;
            }
            win_end = win_end.min(block_end(exclusion));
            let start = exclusion.rect.origin.inline;
            let end = start + exclusion.rect.size.inline;
            match (exclusion.side, self.mirror) {
                (FloatBandSide::Left, None) => inline_start = inline_start.max(end),
                (FloatBandSide::Right, None) => inline_end = inline_end.min(start),
                (FloatBandSide::Left, Some(axis)) => inline_end = inline_end.min(axis - end),
                (FloatBandSide::Right, Some(axis)) => inline_start = inline_start.max(axis - start),
            }
        }
        win_end = win_end.min(self.floats.min_start_above(block_start));
        ((inline_start, inline_end), win_end)
    }
    /// Find the first band of `within` at or below `min_block_start` that fits the box. One that is
    /// too wide for all of `within` goes below every float.
    pub fn find_band_for_box(
        &self,
        min_block_start: f32,
        needed_inline: f32,
        needed_block: f32,
        within: (f32, f32),
    ) -> (f32, f32, f32) {
        let (from, to) = (within.0, within.1.max(within.0));
        if needed_inline > to - from {
            let offset = min_block_start.max(self.max_float_block_end());
            return (offset, from, to);
        }
        let mut offset = min_block_start;
        loop {
            let (inline_start, inline_end) = self.available_band(offset, needed_block, within);
            if inline_end - inline_start >= needed_inline {
                return (offset, inline_start, inline_end);
            }
            let Some(next_offset) = self.next_float_end(offset) else {
                break;
            };
            offset = next_offset;
        }
        let offset = offset.max(self.max_float_block_end());
        (offset, from, to)
    }
    /// Return the block position after clearing the requested float sides.
    pub fn clearance_offset(&self, clear_left: bool, clear_right: bool, current_block: f32) -> f32 {
        self.clearance_offset_before(clear_left, clear_right, current_block, self.floats.len())
    }
    /// Clearance against only the floats that existed before a child's layout.
    pub fn clearance_offset_before(
        &self,
        clear_left: bool,
        clear_right: bool,
        current_block: f32,
        limit: usize,
    ) -> f32 {
        let (clear_left, clear_right) = self.unmirror_sides(clear_left, clear_right);
        let [left_end, right_end] = self.floats.ends_before(limit);
        let mut result = current_block;
        if clear_left {
            result = result.max(left_end);
        }
        if clear_right {
            result = result.max(right_end);
        }
        result
    }
    /// Whether clearing hits an open float that existed before a child's layout.
    pub fn clears_open_float_before(
        &self,
        clear_left: bool,
        clear_right: bool,
        limit: usize,
    ) -> bool {
        let (clear_left, clear_right) = self.unmirror_sides(clear_left, clear_right);
        let limit = limit.min(self.floats.len());
        self.floats.as_slice()[self.open_from.min(limit)..limit]
            .iter()
            .any(|exclusion| match exclusion.side {
                FloatBandSide::Left => clear_left,
                FloatBandSide::Right => clear_right,
            })
    }
    /// Return the greatest block start of all tracked floats.
    pub fn max_float_block_start(&self) -> f32 {
        self.max_block_start
    }
    /// Return the greatest block end of all tracked floats.
    pub fn max_float_block_end(&self) -> f32 {
        let [left_end, right_end] = self.floats.ends_before(self.floats.len());
        left_end.max(right_end).max(0.0)
    }
    /// Return a deterministic fingerprint of every float band input that layout reads.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = KeyHasher::new();
        hasher.write_len(self.floats.len());
        hasher.write_len(self.open_from);
        hasher.write_f32(self.open_margin);
        hasher.write_f32(self.max_block_start);
        hasher.write_f32(self.closed_max_block_start);
        hasher.write_f32(self.open_max_block_start);
        hasher.write_option_f32(self.mirror);
        for exclusion in self.floats.as_slice() {
            hasher.write_u64(exclusion.side as u64);
            hasher.write_rect(exclusion.rect);
        }
        hasher.finish()
    }
}

pub(crate) fn clamp_band(inline_start: f32, inline_end: f32, within: (f32, f32)) -> (f32, f32) {
    let to = within.1.max(within.0);
    let start = inline_start.min(to);
    let end = inline_end.clamp(start, to);
    (start, end)
}

pub(crate) fn overlaps_band(exclusion: &FloatExclusion, band_start: f32, band_end: f32) -> bool {
    let rect = exclusion.rect;
    rect.size.inline > 0.0
        && rect.size.block > 0.0
        && rect.origin.block < band_end
        && rect.origin.block + rect.size.block > band_start
}

/// Parent grid track sizes propagated to a subgridded child.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubgridTracks {
    pub track_sizes: Vec<f32>,
    pub gutter: f32,
}

/// Subgrid gap half-differences carried down to a subgrid's own tracks.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SubgridGaps {
    pub(crate) rows: Vec<(i32, usize, f32)>,
    pub(crate) cols: Vec<(i32, usize, f32)>,
}

/// Which heights of the boxes around it a box reads. The others can change without a new layout of
/// the box, as the height of a long page does with every row that a script adds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OuterHeights {
    None,
    Percentages, // Only the one that its percentages resolve against.
    All,
}

/// Rare layout constraints, allocated only when one leaves its default value.
#[derive(Clone, Debug, PartialEq)]
pub struct ConstraintSpaceRare {
    pub fragmentainer_block_size: Option<f32>,
    /// Content width of the multi-column box whose columns a `column-span: all` box spans.
    pub span_inline: Option<f32>,
    /// Collapsed-border cell border edges `[top, right, bottom, left]`, already halved.
    pub border_override: Option<[f32; 4]>,
    /// What percentage heights of images and other replaced children of a table cell refer to: the
    /// height that is set on the cell, even when the row makes it taller.
    pub replaced_block: Option<f32>,
    /// Empty space above the first line of the block, for a ruby annotation that reaches up.
    pub annotation_space: f32,
    /// Whether the first line is trimmed for `text-box-trim`.
    pub trim_start: bool,
    /// Whether the last line is trimmed for `text-box-trim`.
    pub trim_end: bool,
    /// Inline offset of the start of the line that contains this box, for tab stops.
    pub tab_origin: f32,
    /// Whether the content before a ruby base lets the base keep its leading space.
    pub ruby_keeps_space: bool,
    /// The side of the annotation when `::first-line` sets one.
    pub ruby_under: Option<bool>,
    /// Whether no content follows the ruby column of this base on its line.
    pub ruby_ends_line: bool,
    /// Space that the base of a ruby column takes on a justified line.
    pub ruby_extra: f32,
    /// Whether a part of that space goes before the first and after the last character.
    pub ruby_grows: (bool, bool),
    pub subgrid_cols: Option<SubgridTracks>,
    pub subgrid_rows: Option<SubgridTracks>,
    pub(crate) subgrid_gaps: Option<Arc<SubgridGaps>>,
}

impl ConstraintSpaceRare {
    const DEFAULT: Self = Self {
        fragmentainer_block_size: None,
        span_inline: None,
        border_override: None,
        replaced_block: None,
        annotation_space: 0.0,
        trim_start: false,
        trim_end: false,
        tab_origin: 0.0,
        ruby_keeps_space: false,
        ruby_under: None,
        ruby_ends_line: false,
        ruby_extra: 0.0,
        ruby_grows: (false, false),
        subgrid_cols: None,
        subgrid_rows: None,
        subgrid_gaps: None,
    };
    fn is_default(&self) -> bool {
        *self == Self::DEFAULT
    }
}

impl Default for ConstraintSpaceRare {
    fn default() -> Self {
        Self::DEFAULT
    }
}

static DEFAULT_RARE: ConstraintSpaceRare = ConstraintSpaceRare::DEFAULT;

/// Layout constraints, percentage basis, and propagation state for one box.
#[derive(Clone, Debug, Default)]
pub struct ConstraintSpace {
    pub available: LogicalSize,
    pub pct_inline: Option<f32>,
    pub pct_block: Option<f32>,
    pub fixed_inline: Option<f32>,
    pub fixed_block: Option<f32>,
    pub writing_mode: WritingMode,
    /// The writing mode of the containing block, before this space was reprojected.
    pub cb_writing_mode: WritingMode,
    pub direction: Direction,
    pub is_new_bfc: bool,
    pub quirks_mode: bool,
    /// Margins adjoining this box's top edge, its own included. `fragmentainer_offset` counts
    /// their sum, so a block whose first child collapses through can correct it.
    pub top_strut: MarginStrut,
    pub abs_block_y: f32,
    pub bfc_inline_offset: f32,
    pub bfc_container_inline: f32,
    pub used_inline: Option<f32>,
    pub used_block: Option<f32>,
    pub keep_inline_band: (f32, f32),
    pub definite_block: bool,
    /// Whether the parent's block-start and block-end edges collapse with this box's margins.
    pub stretch_collapses: (bool, bool),
    /// Whether `pct_block` reaches past an auto-height parent. Quirks mode allows that for
    /// percentages only.
    pub quirk_pct_block: bool,
    /// `pct_block` came from a table cell's own height and stops at this box's children.
    pub pct_block_from_cell: bool,
    /// The content of a table cell is measured that has a height to come. Its children that scroll
    /// and have a percentage height take none until then.
    pub(crate) empties_scrollers: bool,
    pub orthogonal: bool,
    /// Measure the content size without the root box's preferred inline size.
    pub ignore_preferred_inline: bool,
    /// The band of absolute block offsets of inline blocks that keep their shaped lines.
    pub keep_inline_extent: Option<(f32, f32)>,
    /// The box that `used_block` makes this high without giving percentages in it a height to
    /// refer to. Flex, table and root spaces set it per box, so it stays inline.
    pub(crate) grown_box: Option<BoxId>,
    /// The box that is laid out as if its preferred block size were `auto`. Inline for the same
    /// reason as `grown_box`.
    pub(crate) content_sized: Option<BoxId>,
    /// Offset of this box's fragmentainer; set for every in-flow box, so it stays inline.
    pub fragmentainer_offset: f32,
    /// Rare constraints, allocated only when one of them leaves its default value.
    pub(crate) rare: Option<Rc<ConstraintSpaceRare>>,
}

impl ConstraintSpace {
    fn rare_fields(&self) -> &ConstraintSpaceRare {
        self.rare.as_deref().unwrap_or(&DEFAULT_RARE)
    }
    /// Set one rare field, allocating storage only for a non-default value.
    pub(crate) fn rare_mut(&mut self) -> &mut ConstraintSpaceRare {
        let rare = self
            .rare
            .get_or_insert_with(|| Rc::new(ConstraintSpaceRare::default()));
        Rc::make_mut(rare)
    }
    fn rare_eq(&self, other: &Self) -> bool {
        match (&self.rare, &other.rare) {
            (None, None) => true,
            (Some(left), Some(right)) if Rc::ptr_eq(left, right) => true,
            _ => self.rare_fields() == other.rare_fields(),
        }
    }
}

impl std::ops::Deref for ConstraintSpace {
    type Target = ConstraintSpaceRare;
    fn deref(&self) -> &ConstraintSpaceRare {
        self.rare_fields()
    }
}

impl PartialEq for ConstraintSpace {
    fn eq(&self, other: &Self) -> bool {
        self.available == other.available
            && self.pct_inline == other.pct_inline
            && self.pct_block == other.pct_block
            && self.fixed_inline == other.fixed_inline
            && self.fixed_block == other.fixed_block
            && self.writing_mode == other.writing_mode
            && self.cb_writing_mode == other.cb_writing_mode
            && self.direction == other.direction
            && self.is_new_bfc == other.is_new_bfc
            && self.quirks_mode == other.quirks_mode
            && self.top_strut == other.top_strut
            && self.abs_block_y == other.abs_block_y
            && self.bfc_inline_offset == other.bfc_inline_offset
            && self.bfc_container_inline == other.bfc_container_inline
            && self.used_inline == other.used_inline
            && self.used_block == other.used_block
            && self.keep_inline_band == other.keep_inline_band
            && self.definite_block == other.definite_block
            && self.stretch_collapses == other.stretch_collapses
            && self.quirk_pct_block == other.quirk_pct_block
            && self.pct_block_from_cell == other.pct_block_from_cell
            && self.empties_scrollers == other.empties_scrollers
            && self.orthogonal == other.orthogonal
            && self.ignore_preferred_inline == other.ignore_preferred_inline
            && self.keep_inline_extent == other.keep_inline_extent
            && self.grown_box == other.grown_box
            && self.content_sized == other.content_sized
            && self.fragmentainer_offset == other.fragmentainer_offset
            && self.rare_eq(other)
    }
}

macro_rules! rare_setters {
    ($($set:ident => $field:ident: $ty:ty, $default:expr;)*) => {
        impl ConstraintSpace {
            $(
                /// Set this rare constraint, keeping storage absent for the default value.
                #[inline]
                pub(crate) fn $set(&mut self, value: $ty) {
                    if self.$field == value {
                        return;
                    }
                    if value == $default {
                        let mut cleared = self.rare_fields().clone();
                        cleared.$field = $default;
                        if cleared.is_default() {
                            self.rare = None;
                            return;
                        }
                    }
                    self.rare_mut().$field = value;
                }
            )*
        }
    };
}

impl ConstraintSpace {
    /// Set the fragmentainer offset. It stays inline, set for every in-flow box.
    #[inline]
    pub(crate) fn set_fragmentainer_offset(&mut self, value: f32) {
        self.fragmentainer_offset = value;
    }
    /// Set the kept inline extent. It stays inline, because a root space sets it for each island.
    #[inline]
    pub(crate) fn set_keep_inline_extent(&mut self, value: Option<(f32, f32)>) {
        self.keep_inline_extent = value;
    }
    /// Set the box that `used_block` makes high. It stays inline, set per flex item.
    #[inline]
    pub(crate) fn set_grown_box(&mut self, value: Option<BoxId>) {
        self.grown_box = value;
    }
    /// Set the content-sized box. It stays inline, set per flex and table space.
    #[inline]
    pub(crate) fn set_content_sized(&mut self, value: Option<BoxId>) {
        self.content_sized = value;
    }
    /// Give the boxes that a kept space names their ids in a new box tree.
    pub(crate) fn renumber_boxes(space: &mut Rc<Self>, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        if space.grown_box.is_none() && space.content_sized.is_none() {
            return;
        }
        let space = Rc::make_mut(space);
        space.grown_box = space.grown_box.and_then(&new_id);
        space.content_sized = space.content_sized.and_then(&new_id);
    }
}

rare_setters! {
    set_fragmentainer_block_size => fragmentainer_block_size: Option<f32>, None;
    set_span_inline => span_inline: Option<f32>, None;
    set_border_override => border_override: Option<[f32; 4]>, None;
    set_replaced_block => replaced_block: Option<f32>, None;
    set_annotation_space => annotation_space: f32, 0.0;
    set_trim_start => trim_start: bool, false;
    set_trim_end => trim_end: bool, false;
    set_tab_origin => tab_origin: f32, 0.0;
    set_ruby_keeps_space => ruby_keeps_space: bool, false;
    set_ruby_under => ruby_under: Option<bool>, None;
    set_ruby_ends_line => ruby_ends_line: bool, false;
    set_ruby_extra => ruby_extra: f32, 0.0;
    set_ruby_grows => ruby_grows: (bool, bool), (false, false);
    set_subgrid_cols => subgrid_cols: Option<SubgridTracks>, None;
    set_subgrid_rows => subgrid_rows: Option<SubgridTracks>, None;
    set_subgrid_gaps => subgrid_gaps: Option<Arc<SubgridGaps>>, None;
}

impl ConstraintSpace {
    /// Build the initial containing block constraint space for a viewport.
    pub fn for_viewport(
        width: f32,
        height: f32,
        writing_mode: WritingMode,
        direction: Direction,
        quirks_mode: bool,
    ) -> Self {
        let available = PhysicalSize { width, height }.to_logical(writing_mode);
        Self {
            available,
            pct_inline: Some(available.inline),
            pct_block: Some(available.block),
            fixed_inline: Some(available.inline),
            fixed_block: Some(available.block),
            writing_mode,
            cb_writing_mode: writing_mode,
            direction,
            is_new_bfc: true,
            quirks_mode,
            bfc_container_inline: available.inline,
            keep_inline_band: (f32::NEG_INFINITY, f32::INFINITY),
            ..Self::default()
        }
    }
    /// The style and constraints of `box_id` when it is the box to measure without its own
    /// preferred block size. Its children are laid out in the returned constraints.
    pub(crate) fn content_sized_box(
        &self,
        box_id: BoxId,
        style: &crate::style_extract::BoxStyle,
    ) -> Option<Box<(crate::style_extract::BoxStyle, Self)>> {
        use crate::style_extract::LengthPctAuto;
        if self.content_sized != Some(box_id) {
            return None;
        }
        let (mut style, mut space) = (style.clone(), self.clone());
        if style.writing_mode.is_vertical() {
            style.width = LengthPctAuto::Auto;
        } else {
            style.height = LengthPctAuto::Auto;
        }
        crate::fc::keyword_limits::clear_block_limits(&mut style);
        space.set_content_sized(None);
        Some(Box::new((style, space)))
    }
    /// The form in which the tests compare spaces: `share` keeps only this one.
    #[cfg(test)]
    pub(crate) fn without_position(&self) -> Self {
        self.normalized(false)
    }
    #[cfg(test)]
    pub(crate) fn without_place(&self) -> Self {
        self.normalized(true)
    }
    /// A copy without what only says where the box is, which does not change how its text is laid
    /// out. `place` keeps the band, extent and strut flag that sizes still depend on. The available
    /// block size stays: a box in the text that runs down the page ends its lines there.
    fn normalized(&self, place: bool) -> Self {
        let mut space = self.clone();
        space.top_strut = self.normalized_top_strut(place);
        space.abs_block_y = 0.0;
        space.keep_inline_band = self.normalized_band(place);
        space.set_fragmentainer_offset(self.normalized_offset());
        space.set_keep_inline_extent(self.normalized_extent(place));
        space
    }
    /// Whether `known` equals this space as `without_position` (`place` false) or `without_place`
    /// (true) would build it, without cloning this space.
    fn equals_normalized(&self, known: &Self, place: bool) -> bool {
        self.available == known.available
            && self.pct_inline == known.pct_inline
            && self.pct_block == known.pct_block
            && self.fixed_inline == known.fixed_inline
            && self.fixed_block == known.fixed_block
            && self.shared_flags() == known.shared_flags()
            && self.normalized_top_strut(place) == known.top_strut
            && known.abs_block_y == 0.0
            && self.bfc_inline_offset == known.bfc_inline_offset
            && self.bfc_container_inline == known.bfc_container_inline
            && self.used_inline == known.used_inline
            && self.used_block == known.used_block
            && self.normalized_band(place) == known.keep_inline_band
            && self.normalized_extent(place) == known.keep_inline_extent
            && self.grown_box == known.grown_box
            && self.content_sized == known.content_sized
            && self.normalized_offset() == known.fragmentainer_offset
            && self.rare_eq(known)
    }
    /// The bools and small enums of a space in one word. The pattern names every field, so a
    /// new field fails to compile until it is classified as shared or position-only.
    #[rustfmt::skip]
    fn shared_flags(&self) -> u64 {
        let Self {
            available: _, pct_inline: _, pct_block: _, fixed_inline: _, fixed_block: _,
            writing_mode, cb_writing_mode, direction, is_new_bfc, quirks_mode,
            top_strut: _, abs_block_y: _, bfc_inline_offset: _, bfc_container_inline: _,
            used_inline: _, used_block: _, keep_inline_band: _, definite_block,
            stretch_collapses, quirk_pct_block, pct_block_from_cell, empties_scrollers,
            orthogonal, ignore_preferred_inline, keep_inline_extent: _, grown_box,
            content_sized, fragmentainer_offset: _,
            rare: _,
        } = self;
        let (subgrid_cols, subgrid_rows, subgrid_gaps) = {
            let rare = self.rare_fields();
            (&rare.subgrid_cols, &rare.subgrid_rows, &rare.subgrid_gaps)
        };
        u64::from(*writing_mode as u8) | u64::from(*cb_writing_mode as u8) << 8
            | u64::from(*direction as u8) << 16 | u64::from(*definite_block) << 24
            | u64::from(*quirks_mode) << 25 | u64::from(*is_new_bfc) << 26
            | u64::from(*orthogonal) << 27 | u64::from(*quirk_pct_block) << 28
            | u64::from(*pct_block_from_cell) << 29 | u64::from(*empties_scrollers) << 30
            | u64::from(*ignore_preferred_inline) << 31 | u64::from(stretch_collapses.0) << 32
            | u64::from(stretch_collapses.1) << 33 | u64::from(content_sized.is_some()) << 34
            | u64::from(grown_box.is_some()) << 35 | u64::from(self.subgrid_cols.is_some()) << 36
            | u64::from(self.subgrid_rows.is_some()) << 37
            | u64::from(self.subgrid_gaps.is_some()) << 38
    }
    /// The fragmentainer offset of `without_position`: only a paginating box needs it.
    fn normalized_offset(&self) -> f32 {
        if self.fragmentainer_block_size.is_some() {
            self.fragmentainer_offset
        } else {
            0.0
        }
    }
    /// The top strut of `without_position` (`place` false) or `without_place` (true).
    fn normalized_top_strut(&self, place: bool) -> MarginStrut {
        if place {
            MarginStrut {
                ignores_quirky: self.top_strut.ignores_quirky,
                ..MarginStrut::default()
            }
        } else {
            MarginStrut::default()
        }
    }
    /// The kept inline band of `without_position` (`place` false) or `without_place` (true).
    fn normalized_band(&self, place: bool) -> (f32, f32) {
        if place {
            self.keep_inline_band
        } else {
            (f32::NEG_INFINITY, f32::INFINITY)
        }
    }
    /// The kept inline extent of `without_position` (`place` false) or `without_place` (true).
    fn normalized_extent(&self, place: bool) -> Option<(f32, f32)> {
        if place {
            self.keep_inline_extent
        } else {
            None
        }
    }
    /// Fingerprint of a space in the form `without_position` or `without_place` gives it. Equal
    /// spaces have equal fingerprints; a collision only costs a comparison.
    fn shared_hash(&self, place: bool) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        mix_word(
            &mut hash,
            canonical_f32_bits(self.available.inline)
                | canonical_f32_bits(self.available.block) << 32,
        );
        mix_word(&mut hash, option_pair(self.pct_inline, self.pct_block));
        mix_word(&mut hash, option_pair(self.fixed_inline, self.fixed_block));
        mix_word(&mut hash, option_pair(self.used_inline, self.used_block));
        mix_word(&mut hash, self.shared_flags());
        let strut = self.normalized_top_strut(place);
        mix_word(
            &mut hash,
            canonical_f32_bits(strut.positive)
                ^ canonical_f32_bits(strut.negative).rotate_left(21)
                ^ canonical_f32_bits(strut.quirky).rotate_left(42)
                ^ u64::from(strut.ignores_quirky).rotate_left(63),
        );
        mix_word(
            &mut hash,
            canonical_f32_bits(self.bfc_inline_offset)
                ^ canonical_f32_bits(self.bfc_container_inline).rotate_left(32),
        );
        let band = self.normalized_band(place);
        mix_word(
            &mut hash,
            canonical_f32_bits(band.0) ^ canonical_f32_bits(band.1).rotate_left(32),
        );
        let extent = self.normalized_extent(place);
        mix_word(
            &mut hash,
            option_pair(extent.map(|extent| extent.0), extent.map(|extent| extent.1)),
        );
        mix_word(
            &mut hash,
            option_pair(self.span_inline, self.replaced_block),
        );
        mix_word(
            &mut hash,
            option_pair(
                self.fragmentainer_block_size,
                Some(self.normalized_offset()),
            ),
        );
        mix_word(
            &mut hash,
            match self.border_override {
                Some(border) => border
                    .iter()
                    .fold(1u64, |hash, value| hash ^ canonical_f32_bits(*value)),
                None => 0,
            },
        );
        mix_word(
            &mut hash,
            canonical_f32_bits(self.annotation_space)
                ^ canonical_f32_bits(self.tab_origin).rotate_left(13)
                ^ canonical_f32_bits(self.ruby_extra).rotate_left(29),
        );
        mix_word(
            &mut hash,
            u64::from(self.trim_start)
                | u64::from(self.trim_end) << 1
                | u64::from(self.ruby_keeps_space) << 2
                | u64::from(self.ruby_under.is_some()) << 3
                | u64::from(self.ruby_under.unwrap_or(false)) << 4
                | u64::from(self.ruby_ends_line) << 5
                | u64::from(self.ruby_grows.0) << 6
                | u64::from(self.ruby_grows.1) << 7,
        );
        hash
    }
    fn write_common_constraints(&self, hasher: &mut KeyHasher, heights: OuterHeights) {
        hasher.write_f32(self.available.inline);
        if heights == OuterHeights::All {
            hasher.write_f32(self.available.block);
        }
        if heights != OuterHeights::None {
            hasher.write_option_f32(self.pct_block);
            hasher.write_bool(self.quirk_pct_block);
        }
        hasher.write_option_f32(self.pct_inline);
        hasher.write_option_f32(self.fixed_inline);
        hasher.write_option_f32(self.fixed_block);
        hasher.write_u64(
            u64::from(self.writing_mode as u8)
                | u64::from(self.cb_writing_mode as u8) << 8
                | u64::from(self.direction as u8) << 16
                | u64::from(self.is_new_bfc) << 24
                | u64::from(self.quirks_mode) << 25
                | u64::from(self.stretch_collapses.0) << 26
                | u64::from(self.stretch_collapses.1) << 27
                | u64::from(self.pct_block_from_cell) << 28
                | u64::from(self.empties_scrollers) << 29
                | u64::from(self.orthogonal) << 30
                | u64::from(self.ignore_preferred_inline) << 31
                | u64::from(self.content_sized.is_some()) << 32
                | u64::from(self.grown_box.is_some()) << 33,
        );
        hasher.write_f32(self.bfc_inline_offset);
        hasher.write_f32(self.bfc_container_inline);
        hasher.write_option_f32(self.span_inline);
        hasher.write_option_f32(self.replaced_block);
        hasher.write_f32(self.annotation_space);
        hasher.write_f32(self.tab_origin);
        hasher.write_f32(self.ruby_extra);
        hasher.write_u64(
            u64::from(self.trim_start)
                | u64::from(self.trim_end) << 1
                | u64::from(self.ruby_keeps_space) << 2
                | u64::from(self.ruby_under.map_or(2, u64::from)) << 3
                | u64::from(self.ruby_ends_line) << 5
                | u64::from(self.ruby_grows.0) << 6
                | u64::from(self.ruby_grows.1) << 7,
        );
    }
    /// Whether an inline block at `abs_block_y` must keep its shaped lines.
    pub fn keeps_inline_block(&self, abs_block_y: f32, block_size: f32) -> bool {
        let band = self.keep_inline_band;
        let band_hit = abs_block_y + block_size >= band.0 && abs_block_y <= band.1;
        let extent_hit = self
            .keep_inline_extent
            .is_some_and(|(top, bottom)| abs_block_y + block_size >= top && abs_block_y <= bottom);
        band_hit || extent_hit
    }
    fn write_border_override(&self, hasher: &mut KeyHasher) {
        hasher.write_bool(self.border_override.is_some());
        if let Some(border) = self.border_override {
            for value in border {
                hasher.write_f32(value);
            }
        }
    }
    fn write_keep_extent(&self, hasher: &mut KeyHasher) {
        hasher.write_bool(self.keep_inline_extent.is_some());
        if let Some((top, bottom)) = self.keep_inline_extent {
            hasher.write_f32(top);
            hasher.write_f32(bottom);
        }
    }
    fn write_keep_constraints(&self, hasher: &mut KeyHasher) {
        hasher.write_f32(self.keep_inline_band.0);
        hasher.write_f32(self.keep_inline_band.1);
        self.write_keep_extent(hasher);
        hasher.write_bool(self.definite_block);
    }
    fn write_size_constraints(&self, hasher: &mut KeyHasher) {
        hasher.write_option_f32(self.used_inline);
        hasher.write_option_f32(self.used_block);
        self.write_border_override(hasher);
        hasher.write_subgrid(self.subgrid_cols.as_ref());
        hasher.write_subgrid(self.subgrid_rows.as_ref());
        hasher.write_subgrid_gaps(self.subgrid_gaps.as_deref());
    }
    /// Hash constraints that affect local fragment geometry for incremental reuse.
    pub fn constraint_hash(&self) -> u64 {
        let mut hasher = KeyHasher::new();
        self.write_common_constraints(&mut hasher, OuterHeights::All);
        hasher.write_f32(self.fragmentainer_offset);
        hasher.write_f32(self.top_strut.positive);
        hasher.write_f32(self.top_strut.negative);
        hasher.write_f32(self.top_strut.quirky);
        hasher.write_bool(self.top_strut.ignores_quirky);
        self.write_keep_constraints(&mut hasher);
        self.write_size_constraints(&mut hasher);
        hasher.finish()
    }
    /// Hash constraints for subtree cache lookup. Absolute block offsets only count for pagination,
    /// and of the heights around the box only `heights` do.
    pub fn layout_cache_hash(&self, heights: OuterHeights) -> u64 {
        let mut hasher = KeyHasher::new();
        self.write_common_constraints(&mut hasher, heights);
        let offset = if self.fragmentainer_block_size.is_some() {
            self.fragmentainer_offset
        } else {
            0.0
        };
        hasher.write_f32(offset);
        self.write_keep_constraints(&mut hasher);
        hasher.write_bool(self.top_strut.ignores_quirky);
        self.write_size_constraints(&mut hasher);
        hasher.finish()
    }
    /// Hash these constraints and an exclusion fingerprint for layout caching.
    pub fn cache_key(&self, exclusion_fingerprint: u64) -> u64 {
        let mut hasher = KeyHasher::new();
        self.write_common_constraints(&mut hasher, OuterHeights::All);
        hasher.write_option_f32(self.fragmentainer_block_size);
        hasher.write_f32(self.fragmentainer_offset);
        hasher.write_f32(self.top_strut.positive);
        hasher.write_f32(self.top_strut.negative);
        hasher.write_f32(self.top_strut.quirky);
        hasher.write_bool(self.top_strut.ignores_quirky);
        self.write_size_constraints(&mut hasher);
        hasher.write_u64(exclusion_fingerprint);
        hasher.finish()
    }
}

/// Static position of an out-of-flow box: a point from the top left of the border box that
/// [`OofCandidate::origin`] names, and the sides of the box's margin box that touch it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OofStaticPosition {
    pub x: f32,
    pub y: f32,
    /// The right side of the margin box is at `x`, not its left side.
    pub x_end: bool,
    /// The bottom side of the margin box is at `y`, not its top side.
    pub y_end: bool,
    /// Centre of the static position rectangle when alignment centres the horizontal axis.
    pub x_center: Option<f32>,
    /// Centre of the static position rectangle when alignment centres the vertical axis.
    pub y_center: Option<f32>,
}

impl OofStaticPosition {
    /// The position with its start sides at `point`, counted from the start edges of a border box
    /// of `size`.
    pub fn at_start(
        point: LogicalPoint,
        size: PhysicalSize,
        mode: WritingMode,
        dir: Direction,
    ) -> Self {
        let rect = LogicalRect {
            origin: point,
            size: LogicalSize::default(),
        }
        .to_physical(size, mode, dir);
        let start = LogicalEdges {
            inline_start: 1.0,
            block_start: 1.0,
            ..LogicalEdges::default()
        }
        .to_physical(mode, dir);
        Self {
            x: rect.x,
            y: rect.y,
            x_end: start.right > 0.0,
            y_end: start.bottom > 0.0,
            x_center: None,
            y_center: None,
        }
    }
}

/// Out-of-flow box waiting for containing-block resolution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OofCandidate {
    pub box_id: BoxId,
    pub static_pos: OofStaticPosition,
    /// The fragment that the static position counts from, or `None` while it is being laid out.
    pub origin: Option<FragmentId>,
    pub is_fixed: bool,
    /// The box that gives this one a containing block other than its own padding box.
    pub inline_cb_owner: Option<BoxId>,
    pub inline_cb_rect: Option<PhysicalRect>,
}

impl OofCandidate {
    pub fn new(box_id: BoxId, static_pos: OofStaticPosition, is_fixed: bool) -> Self {
        Self {
            box_id,
            static_pos,
            origin: None,
            is_fixed,
            inline_cb_owner: None,
            inline_cb_rect: None,
        }
    }

    /// Resolve this box against `rect` if `owner` turns out to be its containing block.
    #[must_use]
    pub fn with_containing_rect(mut self, owner: BoxId, rect: PhysicalRect) -> Self {
        self.inline_cb_owner = Some(owner);
        self.inline_cb_rect = Some(rect);
        self
    }
}

fn canonical_f32_bits(value: f32) -> u64 {
    if value == 0.0 {
        return 0;
    }
    if value.is_nan() {
        return u64::from(f32::NAN.to_bits());
    }
    u64::from(value.to_bits())
}

fn mix_word(hash: &mut u64, bits: u64) {
    *hash = (hash.rotate_left(11) ^ bits).wrapping_mul(0x9e37_79b9_7f4a_7c15);
}

/// Two optional constraint floats in one word: an absent one is zero, a present one has bit 0 set.
fn option_pair(a: Option<f32>, b: Option<f32>) -> u64 {
    let bits = |value: Option<f32>| value.map_or(0, |value| canonical_f32_bits(value) | 1);
    bits(a) | bits(b) << 32
}

/// Distinct constraints one table shares. A page with more than this has more to save by keeping
/// its memory than by sharing every one.
const MAX_SHARED_SPACES: usize = 256;

/// Constraints that many boxes have in common. A long page would otherwise need more memory for
/// them than for its fragments.
#[derive(Clone, Debug, Default)]
pub(crate) struct SharedSpaces {
    /// Spaces by their fingerprint; a bucket holds several when fingerprints collide.
    by_hash: FxHashMap<u64, SmallVec<[Rc<ConstraintSpace>; 1]>>,
    len: usize,
}

impl SharedSpaces {
    /// Share `space` without the fields that only say where its box is.
    pub(crate) fn share_without_position(
        &mut self,
        space: &ConstraintSpace,
    ) -> Rc<ConstraintSpace> {
        self.share(space, false)
    }

    /// Share `space` as far as the size of its box can depend on it.
    pub(crate) fn share_without_place(&mut self, space: &ConstraintSpace) -> Rc<ConstraintSpace> {
        self.share(space, true)
    }

    fn share(&mut self, space: &ConstraintSpace, place: bool) -> Rc<ConstraintSpace> {
        let hash = space.shared_hash(place);
        if let Some(known) = self.find(hash, |known| space.equals_normalized(known, place)) {
            return known;
        }
        self.insert(hash, Rc::new(space.normalized(place)))
    }

    fn find(
        &self,
        hash: u64,
        matches: impl Fn(&ConstraintSpace) -> bool,
    ) -> Option<Rc<ConstraintSpace>> {
        let bucket = self.by_hash.get(&hash)?;
        let known = bucket.iter().find(|known| matches(known))?;
        Some(Rc::clone(known))
    }

    fn insert(&mut self, hash: u64, space: Rc<ConstraintSpace>) -> Rc<ConstraintSpace> {
        if self.len >= MAX_SHARED_SPACES {
            self.by_hash.clear();
            self.len = 0;
        }
        self.len += 1;
        self.by_hash
            .entry(hash)
            .or_default()
            .push(Rc::clone(&space));
        space
    }
}

impl KeyHasher {
    fn write_len(&mut self, len: usize) {
        self.write_u64(u64::try_from(len).unwrap_or(u64::MAX));
    }
    fn write_f32(&mut self, value: f32) {
        self.write_u64(canonical_f32_bits(value));
    }
    fn write_bool(&mut self, value: bool) {
        self.write_u64(u64::from(value));
    }
    fn write_option_f32(&mut self, value: Option<f32>) {
        match value {
            Some(value) => {
                self.write_u64(1);
                self.write_f32(value);
            }
            None => self.write_u64(0),
        }
    }
    fn write_rect(&mut self, rect: LogicalRect) {
        self.write_f32(rect.origin.inline);
        self.write_f32(rect.origin.block);
        self.write_f32(rect.size.inline);
        self.write_f32(rect.size.block);
    }
    fn write_subgrid(&mut self, tracks: Option<&SubgridTracks>) {
        let Some(tracks) = tracks else {
            self.write_u64(0);
            return;
        };
        self.write_u64(1);
        self.write_len(tracks.track_sizes.len());
        for &size in &tracks.track_sizes {
            self.write_f32(size);
        }
        self.write_f32(tracks.gutter);
    }
    fn write_subgrid_gaps(&mut self, gaps: Option<&SubgridGaps>) {
        let Some(gaps) = gaps else {
            self.write_u64(0);
            return;
        };
        self.write_u64(1);
        for list in [&gaps.rows, &gaps.cols] {
            self.write_len(list.len());
            for &(start, count, delta) in list {
                self.write_u64(start as i64 as u64);
                self.write_len(count);
                self.write_f32(delta);
            }
        }
    }
}

/// Fold one word into a 64-bit key. A product never moves a bit down, so without the shift a
/// difference in the top byte of one word stays there and the next word can cancel it.
#[inline]
pub(crate) fn mix_key(key: u64, word: u64) -> u64 {
    let mixed = key ^ word;
    (mixed ^ (mixed >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Hasher for keys that are trusted without a comparison. `FxHasher` keeps a `usize`, which is
/// only 32 bits on wasm.
pub(crate) struct KeyHasher(u64);

impl KeyHasher {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            for (to, from) in word.iter_mut().zip(chunk) {
                *to = *from;
            }
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }
    fn write_u16(&mut self, value: u16) {
        self.write_u64(u64::from(value));
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }
    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.0 = mix_key(self.0, value);
    }
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

#[cfg(test)]
mod tests;
