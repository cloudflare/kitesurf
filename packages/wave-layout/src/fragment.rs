// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Immutable LayoutNG-style fragment tree. The cache of layouts names fragments of it, so it is in
//! a module below this one.

#[cfg(test)]
mod cold_data_tests;
mod block_flows;
mod compact;
mod freed_blocks;
mod layout_cache;
mod look;
mod node_fragments;
mod chunked_map;
mod rare;
mod copy;
mod undo_log;
mod lines;
mod span_arena;
use lines::u32_len;
pub(crate) use lines::shift_line_item;
use undo_log::{follow, InlineChange};
use rare::RareEntry;
#[cfg(test)]
use rare::rare_hash;
pub(crate) use chunked_map::ChunkedMap;
pub use span_arena::SpanView;
pub(crate) use span_arena::SpanArena;
use chunked_map::trim;
use node_fragments::{DenseNodeFragments, SlotKind};
#[cfg(test)]
use node_fragments::NODE_CHUNK_LEN;
#[cfg(test)]
thread_local! {
    pub(crate) static FREE_VISITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    pub(crate) static OVERFLOW_TAKES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

use std::rc::Rc;

use wave_dom::arena::ChunkedArena;
use wave_dom::NodeId;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::context::{ConstraintSpace, MarginStrut, OofCandidate, SharedSpaces};
use crate::fc::block_flow::BlockFlow;
use crate::fc::replay::{renumber_pending, LeftFloats};
use crate::field_text::FieldText;
use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::{BoxId, DenseBits, FragmentId};

pub use layout_cache::LayoutCache;
pub(crate) use look::Look;

const _: () = assert!(std::mem::size_of::<Fragment>() == 60);
const _: () = assert!(std::mem::size_of::<Option<BoxId>>() == 4);
const _: () = assert!(std::mem::size_of::<Option<FragmentId>>() == 4);
const _: () = assert!(std::mem::size_of::<Option<NodeId>>() == 4);
const _: () = assert!(std::mem::size_of::<FragmentGlyph>() == 20);
const _: () = assert!(std::mem::size_of::<FragmentRare>() == 36);
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FragmentGlyph {
    pub glyph_id: u32,
    pub cluster: u32,
    pub advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StickyConstraint {
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
    pub containing_block: PhysicalRect,
    pub containing_block_fragment: Option<FragmentId>,
    pub scroll_container_fragment: Option<FragmentId>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetailedGridInfo {
    pub col_positions: Vec<f32>,
    pub col_sizes: Vec<f32>,
    pub col_gutter: f32,
    pub row_positions: Vec<f32>,
    pub row_sizes: Vec<f32>,
    pub row_gutter: f32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColumnInfo {
    pub count: u32,
    pub used_columns: u32,
    pub width: f32,
    pub gap: f32,
    pub content_height: f32,
    /// Height of the columns when other multi-column boxes are cut between them, else zero.
    pub around_columns: f32,
    /// The first row did not fit in the rest of the outer column: the box starts in the next one.
    pub starts_next_column: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub enum LineItem {
    TextRun {
        node_id: Option<NodeId>,
        /// Generated text box behind a run without a DOM node, or the box of the first letter
        /// that a run of DOM text is in, so paint can find the pseudo-element that styles it.
        generated_by: Option<BoxId>,
        font_id: u32,
        font_size_px: f32,
        glyph_start: u32,
        glyph_len: u32,
        source_start: u32,
        source_end: u32,
        x: f32,
        y: f32,
        width: f32,
        is_rtl: bool,
        is_vertical: bool,
    },
    AtomicBox {
        fragment_id: FragmentId,
        x: f32,
        y: f32,
    },
    InlineBoxDecoration {
        node_id: Option<NodeId>,
        /// Box of an inline pseudo-element, which only paint reads. Geometry and hit testing
        /// match on `node_id`, so they keep ignoring a box that is not an element's.
        generated_by: Option<BoxId>,
        rect: PhysicalRect,
        margin_offset_x: f32,
        opacity: f32,
        /// A cut end continues in another piece of the same element.
        cut_start: bool,
        cut_end: bool,
        /// Total inline length of the earlier pieces of this element in this fragment.
        before: f32,
        /// Whether the element keeps a stand-in fragment when this line is not kept.
        stand_in: bool,
    },
}

/// Whether an inline element on a line keeps a stand-in fragment when the line is not kept.
pub(crate) fn needs_stand_in(item: &LineItem) -> bool {
    matches!(
        item,
        LineItem::InlineBoxDecoration {
            node_id: Some(_),
            stand_in: true,
            ..
        }
    )
}

impl LineItem {
    /// Whether this is the empty run that a `<br>` or a kept newline leaves at the end of its
    /// line. It exists for its rect alone, and no font drew it.
    pub fn is_newline(&self) -> bool {
        matches!(
            self,
            Self::TextRun {
                font_id: u32::MAX,
                glyph_len: 0,
                ..
            }
        )
    }
}

/// What a ruby column takes over and under its baseline: the line box of its base, the em box of
/// the base's content and that of the annotation around the annotation's own baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct RubyExtents {
    pub(crate) line: (f32, f32),
    pub(crate) base: (f32, f32),
    pub(crate) note: (f32, f32),
    /// Distance between the baselines of the base and the annotation.
    pub(crate) note_distance: f32,
    pub(crate) has_base: bool,
    pub(crate) is_under: bool,
    /// Whether the annotation is wider than the base, which is then spread under it.
    pub(crate) is_spread: bool,
}
impl RubyExtents {
    /// How far the base and its annotation reach over and under the baseline.
    pub(crate) fn reach(&self) -> (f32, f32) {
        if self.is_under {
            (
                self.base.0,
                self.base.1.max(self.note_distance + self.note.1),
            )
        } else {
            (
                self.base.0.max(self.note_distance + self.note.0),
                self.base.1,
            )
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineBox {
    pub rect: PhysicalRect,
    pub baseline: f32,
    pub ascent: f32,
    pub descent: f32,
    pub item_start: u32,
    pub item_len: u32,
    pub truncated_by_line_clamp: bool,
    pub central_baseline: bool,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FragmentPayload {
    #[default]
    None,
    LineRange {
        start: u32,
        len: u32,
    },
    EvictedInline {
        line_count: u32,
    },
    Sticky(u32),
    Grid(u32),
    Columns(u32),
}
pub const NO_RARE: u32 = u32::MAX;
pub const NO_EDGES: u32 = u32::MAX;
const FLAG_STACKING_CONTEXT: u32 = 1 << 0;
const FLAG_POSITIONED: u32 = 1 << 1;
const FLAG_FLOAT: u32 = 1 << 2;
const FLAG_CLIPS_OVERFLOW: u32 = 1 << 3;
const FLAG_CUSTOM_INK: u32 = 1 << 4;
const FLAG_CUSTOM_SCROLL: u32 = 1 << 5;
const FLAG_VISIBILITY_HIDDEN: u32 = 1 << 9;
const FLAG_POINTER_EVENTS_NONE: u32 = 1 << 10;
const FLAG_OFFSET_ROOT: u32 = 1 << 11;
const FLAG_BODY: u32 = 1 << 12;
const FLAG_TABLE_PART: u32 = 1 << 13;
const FLAG_IS_FIXED_POSITION: u32 = 1 << 14;
const FLAG_IS_INLINE_LEVEL: u32 = 1 << 15;
const FLAG_SKIPS_CONTENTS: u32 = 1 << 16;
const FLAG_ANCHOR_ZERO_X: u32 = 1 << 17;
const FLAG_ANCHOR_ZERO_Y: u32 = 1 << 18;
const FLAG_BASELINE_IN_CHILDREN: u32 = 1 << 19;
const FLAG_CONTENT_MOVED: u32 = 1 << 20;
const FLAG_OWNS_RARE: u32 = 1 << 21;
/// Behind the ellipsis of its line, so neither it nor anything in it shows.
const FLAG_CUT_OFF: u32 = 1 << 22;
/// Placed by an anchor, which the record of cold fields names.
const FLAG_ANCHORED: u32 = 1 << 23;
/// Cut by a column, so the rest of its content is in another fragment.
const FLAG_SLICED: u32 = 1 << 24;
/// A plain block whose children were freed and can be laid out again in its space.
const FLAG_FREED_BLOCK: u32 = 1 << 25;
/// What a fragment's subtree holds, summed when the fragment finishes.
pub(crate) const SUBTREE_EVICTED: u32 = 1 << 26;
pub(crate) const SUBTREE_SHAPED: u32 = 1 << 27;
pub(crate) const SUBTREE_STICKY: u32 = 1 << 28;
/// Has an entry in `transforms`.
const FLAG_HAS_TRANSFORM: u32 = 1 << 29;
/// Has a record in `extras`.
const FLAG_HAS_EXTRAS: u32 = 1 << 30;
/// Its first child is the outside list marker that layout prepended to it.
const FLAG_MARKER_CHILD: u32 = 1 << 31;
const SUBTREE_MARKS: u32 = SUBTREE_EVICTED | SUBTREE_SHAPED | SUBTREE_STICKY;
const PAYLOAD_SHIFT: u32 = 6;
const PAYLOAD_MASK: u32 = 7 << PAYLOAD_SHIFT;
const PAYLOAD_NONE: u32 = 0;
const PAYLOAD_LINE_RANGE: u32 = 1;
const PAYLOAD_EVICTED_INLINE: u32 = 2;
const PAYLOAD_STICKY: u32 = 3;
const PAYLOAD_GRID: u32 = 4;
const PAYLOAD_COLUMNS: u32 = 5;

/// Bits describing context-dependent state found anywhere in a fragment subtree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SubtreeFlags;

impl SubtreeFlags {
    pub const CONTAINS_UNCONTAINED_FLOAT: u32 = 1 << 8;
    pub const CONTAINS_STICKY: u32 = 1 << 9;
}

/// CSS transform matrix and origin stored sparsely per fragment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FragmentTransform {
    pub matrix: [f32; 6],
    pub origin_pct: [f32; 2],
}

/// Full transform matrix with a perspective row, stored sparsely per fragment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FragmentPerspective {
    pub matrix: [f32; 16],
    pub origin_pct: [f32; 2],
}

/// Edge sets shared by the fragments of a tree, named by the four-byte id in a record.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct RareEdges {
    pub padding: PhysicalEdges,
    pub border: PhysicalEdges,
    pub margin: PhysicalEdges,
}

/// Cold fragment fields stored out of line so `Fragment` fits one cache line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FragmentRare {
    pub edges: u32,
    pub ink_overflow: PhysicalRect,
    pub scroll_overflow: PhysicalSize,
    pub z_index: Option<i32>,
}

impl Default for FragmentRare {
    fn default() -> Self {
        Self {
            edges: NO_EDGES,
            ink_overflow: PhysicalRect::default(),
            scroll_overflow: PhysicalSize::default(),
            z_index: None,
        }
    }
}

/// Hot fragment data packed into an exact 60-byte record.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fragment {
    pub border_rect: PhysicalRect,
    pub box_id: BoxId,
    pub node_id: Option<NodeId>,
    pub first_child: Option<FragmentId>,
    pub next_sibling: Option<FragmentId>,
    pub parent: Option<FragmentId>,
    first_baseline: f32,
    last_baseline: f32,
    flags: u32,
    rare_idx: u32,
    payload_a: u32,
    payload_b: u32,
}

impl Fragment {
    pub fn new(box_id: BoxId, node_id: Option<NodeId>, border_rect: PhysicalRect) -> Self {
        Self {
            border_rect,
            box_id,
            node_id,
            first_child: None,
            next_sibling: None,
            parent: None,
            first_baseline: f32::NAN,
            last_baseline: f32::NAN,
            flags: 0,
            rare_idx: NO_RARE,
            payload_a: 0,
            payload_b: 0,
        }
    }

    #[inline]
    pub(crate) fn border_local(&self) -> PhysicalRect {
        PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: self.border_rect.width,
            height: self.border_rect.height,
        }
    }

    #[inline]
    pub(crate) fn border_size(&self) -> PhysicalSize {
        PhysicalSize {
            width: self.border_rect.width,
            height: self.border_rect.height,
        }
    }

    #[inline]
    fn set_flag(&mut self, mask: u32, value: bool) {
        if value {
            self.flags |= mask;
        } else {
            self.flags &= !mask;
        }
    }

    #[inline]
    pub fn first_baseline(&self) -> Option<f32> {
        (!self.first_baseline.is_nan()).then_some(self.first_baseline)
    }

    #[inline]
    pub fn last_baseline(&self) -> Option<f32> {
        (!self.last_baseline.is_nan()).then_some(self.last_baseline)
    }

    #[inline]
    pub fn set_first_baseline(&mut self, value: Option<f32>) {
        self.first_baseline = value.unwrap_or(f32::NAN);
    }

    #[inline]
    pub fn set_last_baseline(&mut self, value: Option<f32>) {
        self.last_baseline = value.unwrap_or(f32::NAN);
    }

    #[inline]
    pub fn baseline_in_children(&self) -> bool {
        self.flags & FLAG_BASELINE_IN_CHILDREN != 0
    }

    #[inline]
    pub fn set_baseline_in_children(&mut self, value: bool) {
        self.set_flag(FLAG_BASELINE_IN_CHILDREN, value);
    }

    #[inline]
    pub fn is_stacking_context(&self) -> bool {
        self.flags & FLAG_STACKING_CONTEXT != 0
    }

    #[inline]
    pub fn set_stacking_context(&mut self, value: bool) {
        self.set_flag(FLAG_STACKING_CONTEXT, value);
    }

    #[inline]
    pub fn is_positioned(&self) -> bool {
        self.flags & FLAG_POSITIONED != 0
    }

    #[inline]
    pub fn set_positioned(&mut self, value: bool) {
        self.set_flag(FLAG_POSITIONED, value);
    }

    #[inline]
    pub fn is_float(&self) -> bool {
        self.flags & FLAG_FLOAT != 0
    }

    #[inline]
    pub fn set_float(&mut self, value: bool) {
        self.set_flag(FLAG_FLOAT, value);
    }

    /// Whether another box moved the content after the layout of this one, as a table does to align
    /// its cells. The table does that again in the next pass, so the content of a copy moves twice.
    #[inline]
    pub fn has_moved_content(&self) -> bool {
        self.flags & FLAG_CONTENT_MOVED != 0
    }

    #[inline]
    pub(crate) fn is_sliced(&self) -> bool {
        self.flags & FLAG_SLICED != 0
    }

    pub(crate) fn mark_sliced(&mut self) {
        self.set_flag(FLAG_SLICED, true);
    }

    #[inline]
    pub fn clips_overflow(&self) -> bool {
        self.flags & FLAG_CLIPS_OVERFLOW != 0
    }

    #[inline]
    pub fn set_clips_overflow(&mut self, value: bool) {
        self.set_flag(FLAG_CLIPS_OVERFLOW, value);
    }

    #[inline]
    pub fn visibility_hidden(&self) -> bool {
        self.flags & (FLAG_VISIBILITY_HIDDEN | FLAG_CUT_OFF) != 0
    }

    #[inline]
    pub fn set_visibility_hidden(&mut self, value: bool) {
        self.set_flag(FLAG_VISIBILITY_HIDDEN, value);
    }

    #[inline]
    pub fn skips_contents(&self) -> bool {
        self.flags & (FLAG_SKIPS_CONTENTS | FLAG_CUT_OFF) != 0
    }

    #[inline]
    pub fn set_cut_off(&mut self, value: bool) {
        self.set_flag(FLAG_CUT_OFF, value);
    }

    #[inline]
    pub fn set_skips_contents(&mut self, value: bool) {
        self.set_flag(FLAG_SKIPS_CONTENTS, value);
    }

    #[inline]
    pub fn pointer_events_none(&self) -> bool {
        self.flags & FLAG_POINTER_EVENTS_NONE != 0
    }

    #[inline]
    pub fn set_pointer_events_none(&mut self, value: bool) {
        self.set_flag(FLAG_POINTER_EVENTS_NONE, value);
    }

    #[inline]
    pub fn offset_root(&self) -> bool {
        self.flags & FLAG_OFFSET_ROOT != 0
    }

    #[inline]
    pub fn set_offset_root(&mut self, value: bool) {
        self.set_flag(FLAG_OFFSET_ROOT, value);
    }

    #[inline]
    pub fn is_body(&self) -> bool {
        self.flags & FLAG_BODY != 0
    }

    #[inline]
    pub fn set_is_body(&mut self, value: bool) {
        self.set_flag(FLAG_BODY, value);
    }

    #[inline]
    pub fn is_table_part(&self) -> bool {
        self.flags & FLAG_TABLE_PART != 0
    }

    #[inline]
    pub fn set_table_part(&mut self, value: bool) {
        self.set_flag(FLAG_TABLE_PART, value);
    }

    #[inline]
    pub fn is_fixed_position(&self) -> bool {
        self.flags & FLAG_IS_FIXED_POSITION != 0
    }

    #[inline]
    pub fn set_fixed_position(&mut self, value: bool) {
        self.set_flag(FLAG_IS_FIXED_POSITION, value);
    }

    /// Whether the box moves when its default anchor scrolls.
    #[inline]
    pub fn is_anchored(&self) -> bool {
        self.flags & FLAG_ANCHORED != 0
    }

    #[inline]
    pub fn has_transform(&self) -> bool {
        self.flags & FLAG_HAS_TRANSFORM != 0
    }

    /// Whether this is a block whose children were freed.
    #[inline]
    pub fn is_freed_block(&self) -> bool {
        self.flags & FLAG_FREED_BLOCK != 0
    }

    #[inline]
    pub(crate) fn set_freed_block(&mut self, value: bool) {
        self.flags |= if value { SUBTREE_EVICTED } else { 0 };
        self.set_flag(FLAG_FREED_BLOCK, value);
    }

    /// Whether layout prepended an outside list marker as this fragment's first child.
    #[inline]
    pub(crate) fn has_marker_child(&self) -> bool {
        self.flags & FLAG_MARKER_CHILD != 0
    }

    #[inline]
    pub(crate) fn set_marker_child(&mut self, value: bool) {
        self.set_flag(FLAG_MARKER_CHILD, value);
    }

    pub(crate) fn subtree_marks(&self) -> u32 {
        self.flags & SUBTREE_MARKS
    }
    pub(crate) fn add_subtree_marks(&mut self, marks: u32) {
        self.flags |= marks & SUBTREE_MARKS;
    }
    pub(crate) fn remove_subtree_marks(&mut self, marks: u32) {
        self.flags &= !(marks & SUBTREE_MARKS);
    }

    /// Record the axes whose auto insets and margins resolve to zero: bit 0 horizontal.
    #[inline]
    pub fn set_anchor_zero_axes(&mut self, axes: u8) {
        self.set_flag(FLAG_ANCHOR_ZERO_X, axes & 1 != 0);
        self.set_flag(FLAG_ANCHOR_ZERO_Y, axes & 2 != 0);
    }

    /// The axes an anchor placed the box in, as `set_anchor_zero_axes` recorded them.
    #[inline]
    pub fn anchor_zero_axes(&self) -> u8 {
        u8::from(self.flags & FLAG_ANCHOR_ZERO_X != 0)
            | (u8::from(self.flags & FLAG_ANCHOR_ZERO_Y != 0) << 1)
    }

    #[inline]
    pub fn is_inline_level(&self) -> bool {
        self.flags & FLAG_IS_INLINE_LEVEL != 0
    }

    #[inline]
    pub fn set_inline_level(&mut self, value: bool) {
        self.set_flag(FLAG_IS_INLINE_LEVEL, value);
    }

    #[inline]
    pub fn payload(&self) -> FragmentPayload {
        let kind = (self.flags & PAYLOAD_MASK) >> PAYLOAD_SHIFT;
        match kind {
            PAYLOAD_LINE_RANGE => FragmentPayload::LineRange {
                start: self.payload_a,
                len: self.payload_b,
            },
            PAYLOAD_EVICTED_INLINE => FragmentPayload::EvictedInline {
                line_count: self.payload_a,
            },
            PAYLOAD_STICKY => FragmentPayload::Sticky(self.payload_a),
            PAYLOAD_GRID => FragmentPayload::Grid(self.payload_a),
            PAYLOAD_COLUMNS => FragmentPayload::Columns(self.payload_a),
            _ => FragmentPayload::None,
        }
    }

    #[inline]
    pub fn set_payload(&mut self, payload: FragmentPayload) {
        let text_count = self.evicted_text_count();
        self.flags &= !PAYLOAD_MASK;
        self.payload_a = 0;
        self.payload_b = 0;
        let kind = match payload {
            FragmentPayload::None => PAYLOAD_NONE,
            FragmentPayload::LineRange { start, len } => {
                self.payload_a = start;
                self.payload_b = len;
                self.flags |= SUBTREE_SHAPED;
                PAYLOAD_LINE_RANGE
            }
            FragmentPayload::EvictedInline { line_count } => {
                self.payload_a = line_count;
                self.payload_b = text_count;
                self.flags |= SUBTREE_EVICTED;
                PAYLOAD_EVICTED_INLINE
            }
            FragmentPayload::Sticky(index) => {
                self.payload_a = index;
                self.flags |= SUBTREE_STICKY;
                PAYLOAD_STICKY
            }
            FragmentPayload::Grid(index) => {
                self.payload_a = index;
                PAYLOAD_GRID
            }
            FragmentPayload::Columns(index) => {
                self.payload_a = index;
                PAYLOAD_COLUMNS
            }
        };
        self.flags |= kind << PAYLOAD_SHIFT;
    }

    /// How many texts are in text without lines, or 0 if that is not known.
    #[inline]
    pub(crate) fn evicted_text_count(&self) -> u32 {
        match self.payload() {
            FragmentPayload::EvictedInline { .. } => self.payload_b,
            _ => 0,
        }
    }

    #[inline]
    pub(crate) fn set_evicted_text_count(&mut self, count: u32) {
        if matches!(self.payload(), FragmentPayload::EvictedInline { .. }) {
            self.payload_b = count;
        }
    }

    #[inline]
    fn rare<'a>(&self, tree: &'a FragmentTree) -> Option<&'a FragmentRare> {
        if self.rare_idx == NO_RARE {
            return None;
        }
        tree.rare.get(self.rare_idx as usize)
    }

    #[inline]
    pub fn padding(&self, tree: &FragmentTree) -> PhysicalEdges {
        self.rare(tree)
            .map_or_else(PhysicalEdges::default, |record| {
                tree.edge_set(record.edges).padding
            })
    }

    #[inline]
    pub fn border(&self, tree: &FragmentTree) -> PhysicalEdges {
        self.rare(tree)
            .map_or_else(PhysicalEdges::default, |record| {
                tree.edge_set(record.edges).border
            })
    }

    #[inline]
    pub fn margin(&self, tree: &FragmentTree) -> PhysicalEdges {
        self.rare(tree)
            .map_or_else(PhysicalEdges::default, |record| {
                tree.edge_set(record.edges).margin
            })
    }

    #[inline]
    pub fn ink_overflow(&self, tree: &FragmentTree) -> PhysicalRect {
        if self.flags & FLAG_CUSTOM_INK == 0 {
            return self.border_local();
        }
        self.rare(tree)
            .map_or_else(|| self.border_local(), |rare| rare.ink_overflow)
    }

    #[inline]
    pub fn scroll_overflow(&self, tree: &FragmentTree) -> PhysicalSize {
        if self.flags & FLAG_CUSTOM_SCROLL == 0 {
            return self.border_size();
        }
        self.rare(tree)
            .map_or_else(|| self.border_size(), |rare| rare.scroll_overflow)
    }

    #[inline]
    pub fn z_index(&self, tree: &FragmentTree) -> Option<i32> {
        self.rare(tree).and_then(|rare| rare.z_index)
    }

    pub fn padding_rect(&self, tree: &FragmentTree) -> PhysicalRect {
        inset_rect(self.border_rect, self.border(tree))
    }

    pub fn content_rect(&self, tree: &FragmentTree) -> PhysicalRect {
        inset_rect(self.padding_rect(tree), self.padding(tree))
    }

    pub fn margin_rect(&self, tree: &FragmentTree) -> PhysicalRect {
        let margin = self.margin(tree);
        PhysicalRect {
            x: self.border_rect.x - margin.left,
            y: self.border_rect.y - margin.top,
            width: self.border_rect.width + margin.left + margin.right,
            height: self.border_rect.height + margin.top + margin.bottom,
        }
    }
}

/// What belongs to text without lines: the boxes of its inline elements, which have it as parent
/// but are not in its list of children, and every node that shows up in it.
#[derive(Debug, Default)]
struct EvictedText {
    pieces: SmallVec<[FragmentId; 2]>,
    nodes: SmallVec<[NodeId; 4]>,
}

/// Builder for [`Fragment`] allocation with cold fields stored in [`FragmentTree::rare`].
#[derive(Clone, Copy, Debug)]
pub struct FragmentInit {
    box_id: BoxId,
    node_id: Option<NodeId>,
    border_rect: PhysicalRect,
    padding: PhysicalEdges,
    border: PhysicalEdges,
    margin: PhysicalEdges,
    ink_overflow: Option<PhysicalRect>,
    scroll_overflow: Option<PhysicalSize>,
    first_baseline: Option<f32>,
    last_baseline: Option<f32>,
    z_index: Option<i32>,
    is_stacking_context: bool,
    is_positioned: bool,
    is_float: bool,
    clips_overflow: bool,
    is_fixed_position: bool,
    is_inline_level: bool,
    payload: FragmentPayload,
}

impl FragmentInit {
    #[inline]
    pub fn new(box_id: BoxId, node_id: Option<NodeId>, border_rect: PhysicalRect) -> Self {
        Self {
            box_id,
            node_id,
            border_rect,
            padding: PhysicalEdges::default(),
            border: PhysicalEdges::default(),
            margin: PhysicalEdges::default(),
            ink_overflow: None,
            scroll_overflow: None,
            first_baseline: None,
            last_baseline: None,
            z_index: None,
            is_stacking_context: false,
            is_positioned: false,
            is_float: false,
            clips_overflow: false,
            is_fixed_position: false,
            is_inline_level: false,
            payload: FragmentPayload::None,
        }
    }

    #[inline]
    pub fn padding(mut self, value: PhysicalEdges) -> Self {
        self.padding = value;
        self
    }

    #[inline]
    pub fn border(mut self, value: PhysicalEdges) -> Self {
        self.border = value;
        self
    }

    #[inline]
    pub fn margin(mut self, value: PhysicalEdges) -> Self {
        self.margin = value;
        self
    }

    #[inline]
    pub fn ink_overflow(mut self, value: PhysicalRect) -> Self {
        self.ink_overflow = Some(value);
        self
    }

    #[inline]
    pub fn scroll_overflow(mut self, value: PhysicalSize) -> Self {
        self.scroll_overflow = Some(value);
        self
    }

    #[inline]
    pub fn baselines(mut self, first: Option<f32>, last: Option<f32>) -> Self {
        self.first_baseline = first;
        self.last_baseline = last;
        self
    }

    #[inline]
    pub fn z_index(mut self, value: Option<i32>) -> Self {
        self.z_index = value;
        self
    }

    #[inline]
    pub fn stacking_context(mut self, value: bool) -> Self {
        self.is_stacking_context = value;
        self
    }

    #[inline]
    pub fn positioned(mut self, value: bool) -> Self {
        self.is_positioned = value;
        self
    }

    #[inline]
    pub fn float(mut self, value: bool) -> Self {
        self.is_float = value;
        self
    }

    #[inline]
    pub fn clips_overflow(mut self, value: bool) -> Self {
        self.clips_overflow = value;
        self
    }

    #[inline]
    pub fn fixed_position(mut self, value: bool) -> Self {
        self.is_fixed_position = value;
        self
    }

    #[inline]
    pub fn inline_level(mut self, value: bool) -> Self {
        self.is_inline_level = value;
        self
    }

    #[inline]
    pub fn payload(mut self, value: FragmentPayload) -> Self {
        self.payload = value;
        self
    }
}

pub(crate) fn inset_rect(rect: PhysicalRect, edges: PhysicalEdges) -> PhysicalRect {
    PhysicalRect {
        x: rect.x + edges.left,
        y: rect.y + edges.top,
        width: (rect.width - edges.left - edges.right).max(0.0),
        height: (rect.height - edges.top - edges.bottom).max(0.0),
    }
}

#[derive(Clone, Debug)]
pub struct FragmentChildren<'a> {
    tree: &'a FragmentTree,
    next: Option<FragmentId>,
}

impl Iterator for FragmentChildren<'_> {
    type Item = FragmentId;
    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        #[cfg(test)]
        crate::sibling_visits::record();
        self.next = self
            .tree
            .get(current)
            .and_then(|fragment| fragment.next_sibling);
        Some(current)
    }
}

/// The kept rows of a text whose other lines were dropped, in its own block axis.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PartialLines {
    pub(crate) keep_top: f32,
    pub(crate) keep_bottom: f32,
    /// All lines of the text, including those that were dropped.
    pub(crate) line_count: u32,
}

/// What a container cannot ask text without lines for, or give it again: the space it was laid out
/// in and where its last line ends (only set without them).
#[derive(Clone, Debug)]
pub(crate) struct EvictedLayout {
    /// Text mostly has the same space as the text around it, so they share this one. A long page
    /// would otherwise need more memory for the spaces than for the fragments.
    pub(crate) space: Rc<ConstraintSpace>,
    pub(crate) lines_end: f32,
}

/// Where a line of a text without lines was, along the block axis of the text.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EvictedLine {
    pub(crate) start: f32,
    pub(crate) end: f32,
    pub(crate) baseline: f32,
}

/// What a block needs to lay its children out again after they were freed.
#[derive(Clone, Debug)]
pub(crate) struct FreedBlock {
    pub(crate) space: Rc<ConstraintSpace>,
    pub(crate) offset: f32,
    pub(crate) top_strut: crate::context::MarginStrut,
    pub(crate) border_size: PhysicalSize,
    pub(crate) first_baseline: Option<f32>,
    pub(crate) last_baseline: Option<f32>,
    pub(crate) child_count: usize,
    pub(crate) inline_sizes: Box<[crate::fc::text_sizes::InlineSize]>,
    /// Stand-in piece rects for the inline roots that need them, flat across the block.
    pub(crate) inline_pieces: Box<[crate::fc::text_sizes::InlinePiece]>,
}

/// The cold fields of one fragment. A fragment keeps a record of these only when it has at least
/// one of them, so the tree pays for a single map of them and not one map for each kind.
#[derive(Debug, Default)]
struct FragmentExtras {
    fixed_cb: bool,
    perspective: Option<FragmentPerspective>,
    /// Baseline records a subgrid hands to the grid that holds its shared tracks.
    subgrid_baselines: Option<Vec<crate::fc::grid::shared_baselines::SharedBaseline>>,
    ruby_extents: Option<RubyExtents>,
    /// The text of each `<input>` and `<textarea>`. It is shared with the layouts that reuse it,
    /// because a long text would cost more to copy than the page around it.
    field_text: Option<Rc<FieldText>>,
    /// The default anchor and the axes that it places the box in: bit 0 horizontal.
    anchor_link: Option<(FragmentId, u8)>,
    /// Columns whose text was already looked at since the last layout.
    columns_checked: bool,
}

impl FragmentExtras {
    fn is_empty(&self) -> bool {
        !self.fixed_cb
            && self.perspective.is_none()
            && self.subgrid_baselines.is_none()
            && self.ruby_extents.is_none()
            && self.field_text.is_none()
            && self.anchor_link.is_none()
            && !self.columns_checked
    }
}

#[derive(Debug, Default)]
pub struct FragmentTree {
    fragments: ChunkedArena<Fragment>,
    rare: Vec<FragmentRare>,
    rare_index: FxHashMap<u64, RareEntry>,
    /// A slot whose owner may have changed its record since it was last indexed.
    rare_changed: Option<(u32, FragmentId)>,
    /// The hash of the record stored last, which its neighbors usually share.
    rare_last: Option<u64>,
    /// Unique edge sets named by the rare records of this tree.
    edges: Vec<RareEdges>,
    /// The latest edge record of each hash of it. A collision only costs a second record.
    edge_index: FxHashMap<u64, u32>,
    /// The last source and new edge ids that a copy mapped, as neighbors often share a set.
    edge_copy: Option<(u32, u32)>,
    lines: SpanArena<LineBox>,
    line_items: SpanArena<LineItem>,
    shaped_glyphs: SpanArena<FragmentGlyph>,
    sticky_constraints: Vec<StickyConstraint>,
    grid_infos: Vec<DetailedGridInfo>,
    column_infos: Vec<ColumnInfo>,
    transforms: FxHashMap<FragmentId, FragmentTransform>,
    /// The cold fields of the fragments that have any, in one record per fragment.
    extras: FxHashMap<FragmentId, Box<FragmentExtras>>,
    has_perspective: bool,
    /// Inline elements with a child that reaches over their own box. Their rect takes it in only
    /// while they paint nothing, so of all inline elements these need a layout when that changes.
    wide_spans: rustc_hash::FxHashSet<NodeId>,
    root: Option<FragmentId>,
    viewport: PhysicalSize,
    node_fragments: DenseNodeFragments,
    node_extra_fragments: FxHashMap<NodeId, SmallVec<[FragmentId; 2]>>,
    /// Nodes that have a list in `node_extra_fragments` or `split_parts`, or had one once.
    node_extra_nodes: DenseBits,
    inline_node_extra: FxHashMap<NodeId, SmallVec<[FragmentId; 2]>>,
    inline_extra_seen: FxHashSet<(NodeId, FragmentId)>,
    inline_log: SpanArena<InlineChange>,
    /// How many marks are still open. Only a rollback to one of them can undo a registration,
    /// so none is logged while this is zero.
    open_marks: u32,
    #[cfg(test)]
    inline_log_peak: usize,
    /// Fragments of floated first letters, by the text node they start. The rest of that text
    /// has its own fragment in `node_fragments`, which holds one per node.
    letter_fragments: FxHashMap<NodeId, FragmentId>,
    /// Blocks that hold the block children of an inline element, and that element.
    split_blocks: FxHashMap<FragmentId, NodeId>,
    /// Every fragment with a part of an inline element that blocks split, in tree order.
    split_parts: FxHashMap<NodeId, SmallVec<[FragmentId; 4]>>,
    replaced: FxHashMap<FragmentId, Option<FragmentId>>,
    has_evicted: bool,
    alloc_order: Vec<FragmentId>,
    evicted_text: FxHashMap<FragmentId, EvictedText>,
    slices: FxHashMap<FragmentId, SmallVec<[(usize, NodeId); 1]>>, // With the place in the text.
    pub(crate) evicted_layouts: ChunkedMap<EvictedLayout>,
    /// How far a container moved the content of an evicted layout, only when it is not zero.
    evicted_shifts: FxHashMap<FragmentId, (f32, f32)>,
    /// Empty space below the last line, for each box that holds lines on a page with ruby.
    inline_bottom_gaps: ChunkedMap<f32>,
    flows: ChunkedMap<BlockFlow>,
    /// The kept rows of the very large texts that are partial. Almost none of the evicted texts
    /// have any, so they are kept apart.
    partial_lines: FxHashMap<FragmentId, PartialLines>,
    /// Where the lines of text in columns that has none were, along its block axis.
    pub(crate) evicted_lines: FxHashMap<FragmentId, Box<[EvictedLine]>>,
    /// The collapsed margins of boxes that collapse through, which many blocks have. Kept apart
    /// from `extras` so that the large cold record is only made for the rare rest.
    collapsed_margins: ChunkedMap<(MarginStrut, MarginStrut)>,
    pub(crate) freed_blocks: FxHashMap<FragmentId, FreedBlock>,
    /// The blocks that a read laid out again, with what lays them out once they are freed again.
    pub(crate) thawed_blocks: FxHashMap<FragmentId, FreedBlock>,
    /// Piece rects of the freed block being laid out now, while its record is taken.
    pub(crate) pending_inline_pieces: Box<[crate::fc::text_sizes::InlinePiece]>,
    freed_dirty: bool,
    /// Reused scratch for freeing blocks: the ids to free, the nodes walked and their marks.
    freed_scratch: Vec<FragmentId>,
    walk_scratch: Vec<NodeId>,
    stand_in_marks: DenseBits,
    /// Fragments whose stand-in pieces are their children, so freeing counts them.
    stand_in_parents: DenseBits,
    spaces: SharedSpaces,
    /// The out-of-flow boxes that a box left to its ancestors, by the fragment of the box. Their
    /// static positions count from fragments in it, so they stay right wherever it goes.
    pending_oofs: FxHashMap<FragmentId, Vec<OofCandidate>>,
    left_floats: FxHashMap<FragmentId, LeftFloats>,
    child_index: std::cell::OnceCell<crate::child_index::ChildIndex>,
    /// The inputs and answer of the last `has_dead_lines` scan, so a repeat asks nothing.
    dead_lines_key: std::cell::Cell<(usize, usize, usize, u32)>,
    dead_lines: std::cell::Cell<bool>,
    /// Bumped by line payload changes that leave the line and fragment counts as they were.
    line_epoch: u32,
    /// The epoch at which compact last moved the line storage to match the fragments.
    lines_epoch: u32,
    /// Boxes of the fragments that the last compact freed, for the layout cache to forget.
    freed_boxes: Vec<BoxId>,
    /// Fragments whose insides changed since the screen was last painted. `None` means that any
    /// fragment may have changed.
    pub(crate) paint_stale: Option<Vec<FragmentId>>,
}

impl FragmentTree {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn clear(&mut self) {
        self.node_fragments.clear();
        *self = Self::default();
    }
    /// Give back spare room that the tree's vectors and maps grew for a larger page.
    pub fn shrink_to_fit(&mut self) {
        trim(&mut self.rare);
        trim(&mut self.edges);
        self.rare_index.shrink_to_fit();
        self.edge_index.shrink_to_fit();
        self.lines.shrink_to_fit();
        self.line_items.shrink_to_fit();
        self.shaped_glyphs.shrink_to_fit();
        trim(&mut self.alloc_order);
        self.inline_log.shrink_to_fit();
        self.extras.shrink_to_fit();
        self.partial_lines.shrink_to_fit();
        self.evicted_shifts.shrink_to_fit();
        self.evicted_lines.shrink_to_fit();
        self.node_fragments.shrink_to_fit();
        self.node_extra_fragments.shrink_to_fit();
        self.invalidate_child_index();
    }
    /// Make room for a tree about as large as `other`. After a small change most of it is copied,
    /// and growing in steps would move and hash each part of it several times.
    pub(crate) fn reserve_like(&mut self, other: &Self) {
        let room = |len: usize| len + len / 8;
        self.alloc_order.reserve(room(other.len()));
        self.node_fragments.reserve(other.node_fragments.len());
    }
    /// The number of fragment ids given out so far, with those of dropped fragments. Every id is
    /// below it, so it is the length of a table by fragment.
    pub(crate) fn slot_count(&self) -> usize {
        self.fragments.len()
    }
    #[inline]
    pub fn alloc_fragment(&mut self, init: FragmentInit) -> FragmentId {
        let mut fragment = Fragment::new(init.box_id, init.node_id, init.border_rect);
        fragment.set_first_baseline(init.first_baseline);
        fragment.set_last_baseline(init.last_baseline);
        fragment.set_stacking_context(init.is_stacking_context);
        fragment.set_positioned(init.is_positioned);
        fragment.set_float(init.is_float);
        fragment.set_clips_overflow(init.clips_overflow);
        fragment.set_fixed_position(init.is_fixed_position);
        fragment.set_inline_level(init.is_inline_level);
        fragment.set_payload(init.payload);
        self.has_evicted |= matches!(init.payload, FragmentPayload::EvictedInline { .. });
        let border_local = fragment.border_local();
        let border_size = fragment.border_size();
        let ink = init.ink_overflow.unwrap_or(border_local);
        let scroll = init.scroll_overflow.unwrap_or(border_size);
        let custom_ink = ink != border_local;
        let custom_scroll = scroll != border_size;
        fragment.set_flag(FLAG_CUSTOM_INK, custom_ink);
        fragment.set_flag(FLAG_CUSTOM_SCROLL, custom_scroll);
        let needs_rare = init.padding != PhysicalEdges::default()
            || init.border != PhysicalEdges::default()
            || init.margin != PhysicalEdges::default()
            || init.z_index.is_some()
            || custom_ink
            || custom_scroll;
        let id = self.push_fragment(fragment);
        if needs_rare {
            // An overflow that is only the size of the box would make every record a different one.
            // Nothing reads it, as the flags say that the box has none of its own.
            let edges = self.intern_edges(RareEdges {
                padding: init.padding,
                border: init.border,
                margin: init.margin,
            });
            let rare = FragmentRare {
                edges,
                ink_overflow: if custom_ink {
                    ink
                } else {
                    PhysicalRect::default()
                },
                scroll_overflow: if custom_scroll {
                    scroll
                } else {
                    PhysicalSize::default()
                },
                z_index: init.z_index,
            };
            self.put_rare(id, rare);
        }
        id
    }
    fn push_fragment(&mut self, fragment: Fragment) -> FragmentId {
        let node_id = fragment.node_id;
        let index = self.fragments.alloc(fragment);
        let Some(id) = FragmentId::from_index(index) else {
            self.fragments.free(index);
            return FragmentId::FIRST;
        };
        self.alloc_order.push(id);
        if let Some(node) = node_id {
            self.register_node_fragment(node, id);
        }
        id
    }
    fn register_node_fragment(&mut self, node: NodeId, id: FragmentId) {
        let Some(&first) = self.node_fragments.get(SlotKind::First, &node) else {
            self.node_fragments.insert(SlotKind::First, node, id);
            return;
        };
        self.node_extra_nodes.insert(node.index());
        let list = self.node_extra_fragments.entry(node).or_insert_with(|| {
            let mut v = SmallVec::new();
            v.push(first);
            v
        });
        list.push(id);
    }
    fn unregister_node(&mut self, node_id: Option<NodeId>, id: FragmentId) {
        let Some(node) = node_id else { return };
        if !self.node_extra_fragments.is_empty() {
            if let Some(list) = self.node_extra_fragments.get_mut(&node) {
                // The list has the first fragment too, so what is left of it says which one is
                // first now. A list of one goes, or a later removal of that one would bring an old
                // fragment back.
                list.retain(|candidate| *candidate != id);
                let (first, is_single) = (list.first().copied(), list.len() < 2);
                if is_single {
                    self.node_extra_fragments.remove(&node);
                }
                if let Some(first) = first {
                    self.node_fragments.insert(SlotKind::First, node, first);
                }
                return;
            }
        }
        if self.node_fragments.get(SlotKind::First, &node) == Some(&id) {
            self.node_fragments.remove(SlotKind::First, &node);
        }
    }
    pub fn set_padding(&mut self, id: FragmentId, padding: PhysicalEdges) {
        if self.get(id).map(|fragment| fragment.padding(self)) == Some(padding) {
            return;
        }
        self.change_edges(id, |edges| edges.padding = padding);
    }

    pub fn set_border(&mut self, id: FragmentId, border: PhysicalEdges) {
        if self.get(id).map(|fragment| fragment.border(self)) == Some(border) {
            return;
        }
        self.change_edges(id, |edges| edges.border = border);
    }

    pub fn set_margin(&mut self, id: FragmentId, margin: PhysicalEdges) {
        if self.get(id).map(|fragment| fragment.margin(self)) == Some(margin) {
            return;
        }
        self.change_edges(id, |edges| edges.margin = margin);
    }

    /// The edge set of `id`, or None when the fragment is gone.
    fn edges_of(&self, id: FragmentId) -> Option<RareEdges> {
        let fragment = self.get(id)?;
        let id = fragment.rare(self).map_or(NO_EDGES, |record| record.edges);
        Some(self.edge_set(id))
    }

    /// Change one part of the edge set, and share the new set when another fragment has it.
    fn change_edges(&mut self, id: FragmentId, change: impl FnOnce(&mut RareEdges)) {
        let Some(mut edges) = self.edges_of(id) else {
            return;
        };
        change(&mut edges);
        let edges = self.intern_edges(edges);
        if let Some(record) = self.own_rare(id) {
            record.edges = edges;
        }
    }

    pub fn set_z_index(&mut self, id: FragmentId, z_index: Option<i32>) {
        if self.get(id).map(|fragment| fragment.z_index(self)) == Some(z_index) {
            return;
        }
        if let Some(rare) = self.own_rare(id) {
            rare.z_index = z_index;
        }
    }

    /// Set or clear `mask` on the fragment of `id`, when it is still in the tree.
    fn mark_flag(&mut self, id: FragmentId, mask: u32, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_flag(mask, value);
        }
    }

    /// The cold record of `id`, when it has any cold data at all.
    #[inline]
    fn extras_of(&self, id: FragmentId) -> Option<&FragmentExtras> {
        if self.get(id).is_some_and(|f| f.flags & FLAG_HAS_EXTRAS == 0) {
            return None;
        }
        self.extras.get(&id).map(|record| &**record)
    }

    /// The cold record of `id`, made when it has none yet.
    fn extras_entry(&mut self, id: FragmentId) -> &mut FragmentExtras {
        self.mark_flag(id, FLAG_HAS_EXTRAS, true);
        self.extras.entry(id).or_default()
    }

    /// Drop the cold record of `id` once nothing is left in it.
    fn prune_extras(&mut self, id: FragmentId) {
        if self.extras.get(&id).is_some_and(|record| record.is_empty()) {
            self.extras.remove(&id);
            self.mark_flag(id, FLAG_HAS_EXTRAS, false);
        }
    }

    /// Clear the cold fields that `clear` names, and drop the record when nothing else is left.
    fn clear_extras(&mut self, id: FragmentId, clear: impl FnOnce(&mut FragmentExtras)) {
        let Some(record) = self.extras.get_mut(&id) else {
            return;
        };
        clear(record);
        self.prune_extras(id);
    }

    /// Remember that `id` owns stand-in pieces, which a free counts as children of `id`.
    pub(crate) fn mark_stand_in_parent(&mut self, id: FragmentId) {
        self.stand_in_parents.insert(id.index());
    }

    /// Whether `id` has stand-in pieces, which are its children without being in its child list.
    pub(crate) fn has_stand_in_children(&self, id: FragmentId) -> bool {
        self.stand_in_parents.contains(id.index())
    }

    /// Free the slot of a fragment. Another fragment gets the same id next, so every table with
    /// the id as its key must forget it here. Lookups by node are the work of the caller.
    fn free_fragment(&mut self, id: FragmentId) {
        self.stand_in_parents.remove(id.index());
        fn forget<V>(map: &mut FxHashMap<FragmentId, V>, id: FragmentId) {
            if !map.is_empty() {
                map.remove(&id);
            }
        }
        self.drop_extras(id);
        forget(&mut self.transforms, id);
        self.mark_flag(id, FLAG_HAS_TRANSFORM | FLAG_HAS_EXTRAS, false);
        forget(&mut self.split_blocks, id);
        forget(&mut self.replaced, id);
        forget(&mut self.evicted_text, id);
        forget(&mut self.slices, id);
        forget(&mut self.evicted_shifts, id);
        forget(&mut self.partial_lines, id);
        forget(&mut self.evicted_lines, id);
        forget(&mut self.freed_blocks, id);
        forget(&mut self.thawed_blocks, id);
        forget(&mut self.pending_oofs, id);
        forget(&mut self.left_floats, id);
        if !self.evicted_layouts.is_empty() {
            self.evicted_layouts.remove(id);
        }
        if !self.flows.is_empty() {
            self.flows.remove(id);
        }
        self.fragments.free(id.index());
    }

    /// Drop the whole cold record of a fragment that left the tree, and its perspective flag.
    fn drop_extras(&mut self, id: FragmentId) {
        if !self.inline_bottom_gaps.is_empty() {
            self.inline_bottom_gaps.remove(id);
        }
        if !self.collapsed_margins.is_empty() {
            self.collapsed_margins.remove(id);
        }
        if self.extras.is_empty() {
            return;
        }
        let had_perspective = self
            .extras
            .remove(&id)
            .is_some_and(|record| record.perspective.is_some());
        if had_perspective {
            self.has_perspective = self
                .extras
                .values()
                .any(|record| record.perspective.is_some());
        }
    }

    pub fn set_collapsed_margin(
        &mut self,
        id: FragmentId,
        strut: crate::context::MarginStrut,
        before_end: crate::context::MarginStrut,
    ) {
        if strut.is_empty() {
            self.collapsed_margins.remove(id);
            return;
        }
        self.collapsed_margins.insert(id, (strut, before_end));
    }

    pub(crate) fn clear_collapsed_margin(&mut self, id: FragmentId) {
        self.collapsed_margins.remove(id);
    }

    pub fn collapsed_margin(&self, id: FragmentId) -> crate::context::MarginStrut {
        self.collapsed_margins
            .get(id)
            .map_or_else(Default::default, |margins| margins.0)
    }

    /// The collapsed margin that places the box itself: its own end margin only moves what follows.
    pub fn collapsed_margin_before_end(&self, id: FragmentId) -> crate::context::MarginStrut {
        self.collapsed_margins
            .get(id)
            .map_or_else(Default::default, |margins| margins.1)
    }

    pub(crate) fn set_subgrid_baselines(
        &mut self,
        id: FragmentId,
        records: Vec<crate::fc::grid::shared_baselines::SharedBaseline>,
    ) {
        self.extras_entry(id).subgrid_baselines = Some(records);
    }

    pub(crate) fn take_subgrid_baselines(
        &mut self,
        id: FragmentId,
    ) -> Vec<crate::fc::grid::shared_baselines::SharedBaseline> {
        let records = self
            .extras
            .get_mut(&id)
            .and_then(|record| record.subgrid_baselines.take());
        self.prune_extras(id);
        records.unwrap_or_default()
    }

    pub(crate) fn has_subgrid_baselines(&self, id: FragmentId) -> bool {
        self.extras_of(id)
            .is_some_and(|record| record.subgrid_baselines.is_some())
    }

    pub fn set_transform(
        &mut self,
        id: FragmentId,
        transform: Option<[f32; 6]>,
        origin_pct: [f32; 2],
    ) {
        match transform {
            Some(matrix) => {
                self.transforms
                    .insert(id, FragmentTransform { matrix, origin_pct });
                self.mark_flag(id, FLAG_HAS_TRANSFORM, true);
            }
            None => {
                self.transforms.remove(&id);
                self.mark_flag(id, FLAG_HAS_TRANSFORM, false);
            }
        }
    }

    pub(crate) fn has_transforms(&self) -> bool {
        !self.transforms.is_empty()
    }

    /// The transform record of `id`, testing the flag on the fragment already at hand.
    #[inline]
    pub(crate) fn transform_of(&self, id: FragmentId, f: &Fragment) -> Option<&FragmentTransform> {
        if !f.has_transform() {
            return None;
        }
        self.transforms.get(&id)
    }

    pub fn transform(&self, id: FragmentId) -> Option<[f32; 6]> {
        let fragment = self.get(id)?;
        self.transform_of(id, fragment).map(|t| t.matrix)
    }

    pub fn transform_origin_pct(&self, id: FragmentId) -> [f32; 2] {
        let Some(fragment) = self.get(id) else {
            return [0.5, 0.5];
        };
        self.transform_of(id, fragment)
            .map_or([0.5, 0.5], |t| t.origin_pct)
    }

    pub(crate) fn set_anchor_link(&mut self, id: FragmentId, anchor: FragmentId, axes: u8) {
        self.extras_entry(id).anchor_link = Some((anchor, axes));
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_flag(FLAG_ANCHORED, true);
        }
    }

    pub(crate) fn anchor_link(&self, id: FragmentId) -> Option<(FragmentId, u8)> {
        self.extras_of(id).and_then(|record| record.anchor_link)
    }

    pub fn set_perspective_transform(
        &mut self,
        id: FragmentId,
        matrix: Option<[f32; 16]>,
        origin_pct: [f32; 2],
    ) {
        match matrix {
            Some(matrix) => {
                let perspective = FragmentPerspective { matrix, origin_pct };
                self.extras_entry(id).perspective = Some(perspective);
                self.has_perspective = true;
            }
            None => self.remove_perspective(id),
        }
    }

    fn remove_perspective(&mut self, id: FragmentId) {
        let mut removed = false;
        self.clear_extras(id, |record| removed = record.perspective.take().is_some());
        if removed {
            self.has_perspective = self
                .extras
                .values()
                .any(|record| record.perspective.is_some());
        }
    }

    pub(crate) fn has_perspective(&self) -> bool {
        self.has_perspective
    }

    pub(crate) fn perspective_transform(&self, id: FragmentId) -> Option<FragmentPerspective> {
        self.extras_of(id).and_then(|record| record.perspective)
    }

    pub(crate) fn fixed_cb(&self, id: FragmentId) -> bool {
        self.extras_of(id).is_some_and(|record| record.fixed_cb)
    }

    pub fn set_fixed_cb(&mut self, id: FragmentId, value: bool) {
        if value {
            self.extras_entry(id).fixed_cb = true;
        } else if let Some(record) = self.extras.get_mut(&id) {
            record.fixed_cb = false;
            if record.is_empty() {
                self.extras.remove(&id);
            }
        }
    }

    pub fn set_fixed_position(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_fixed_position(value);
        }
    }

    pub fn set_inline_level(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_inline_level(value);
        }
    }

    pub fn set_visibility_hidden(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_visibility_hidden(value);
        }
    }

    pub fn set_pointer_events_none(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_pointer_events_none(value);
        }
    }

    pub fn set_skips_contents(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_skips_contents(value);
        }
    }

    pub fn set_offset_root(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_offset_root(value);
        }
    }

    pub fn set_is_body(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_is_body(value);
        }
    }

    pub fn set_table_part(&mut self, id: FragmentId, value: bool) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_table_part(value);
        }
    }

    /// Record how far the ruby column `id` reaches around its baseline.
    pub(crate) fn set_ruby_extents(&mut self, id: FragmentId, extents: RubyExtents) {
        self.extras_entry(id).ruby_extents = Some(extents);
    }

    /// How far the ruby column `id` reaches around its baseline.
    pub(crate) fn ruby_extents(&self, id: FragmentId) -> Option<RubyExtents> {
        self.extras_of(id).and_then(|record| record.ruby_extents)
    }

    /// Record the empty space below the last line of an inline formatting context.
    pub fn set_inline_bottom_gap(&mut self, id: FragmentId, gap: f32) {
        self.inline_bottom_gaps.insert(id, gap);
    }

    /// Empty space below the last line of `id`, when it holds lines.
    pub fn inline_bottom_gap(&self, id: FragmentId) -> Option<f32> {
        self.inline_bottom_gaps.get(id).copied()
    }

    /// Whether any fragment since the last layout had its text evicted. It can outlast them, so
    /// only `false` says something about the tree: a search for evicted text finds none.
    pub fn has_evicted(&self) -> bool {
        self.has_evicted
    }

    /// Keep the space of text that is or can be evicted, or of columns around some. Only the
    /// container knows it: a cell is as wide as its column, and a float as its text.
    pub(crate) fn keep_evicted_layout(
        &mut self,
        id: FragmentId,
        space: &ConstraintSpace,
        lines_end: f32,
    ) {
        let layout = EvictedLayout {
            space: self.spaces.share_without_position(space),
            lines_end,
        };
        self.evicted_layouts.insert(id, layout);
        if !self.evicted_shifts.is_empty() {
            self.evicted_shifts.remove(&id);
        }
        if !self.partial_lines.is_empty() || !self.evicted_lines.is_empty() {
            self.partial_lines.remove(&id);
            self.evicted_lines.remove(&id);
        }
    }

    pub(crate) fn evicted_layout(&self, id: FragmentId) -> Option<&EvictedLayout> {
        self.evicted_layouts.get(id)
    }

    pub(crate) fn evicted_shift(&self, id: FragmentId) -> Option<(f32, f32)> {
        self.evicted_shifts.get(&id).copied()
    }

    fn set_evicted_shift(&mut self, id: FragmentId, shift: (f32, f32)) {
        if shift == (0.0, 0.0) {
            self.evicted_shifts.remove(&id);
        } else {
            self.evicted_shifts.insert(id, shift);
        }
    }

    /// Keep where the lines of a text that has none were, along its block axis.
    pub(crate) fn set_evicted_lines(&mut self, id: FragmentId, lines: Vec<EvictedLine>) {
        if !lines.is_empty() && self.evicted_layouts.contains_key(id) {
            self.evicted_lines.insert(id, lines.into());
        }
    }

    /// Whether columns hold the fragment `id`, directly or around it.
    pub(crate) fn in_columns(&self, id: FragmentId) -> bool {
        std::iter::successors(Some(id), |&id| self.get(id)?.parent).any(|id| {
            matches!(
                self.get(id).map(Fragment::payload),
                Some(FragmentPayload::Columns(_))
            )
        })
    }

    /// The kept rows of a text that has only some of its lines.
    pub(crate) fn partial_lines(&self, id: FragmentId) -> Option<PartialLines> {
        self.partial_lines.get(&id).copied()
    }

    /// Record or clear the kept rows of a text whose other lines were dropped.
    pub(crate) fn set_partial_lines(&mut self, id: FragmentId, partial: Option<PartialLines>) {
        if !self.evicted_layouts.contains_key(id) {
            return;
        }
        match partial {
            Some(partial) => {
                self.partial_lines.insert(id, partial);
            }
            None => {
                self.partial_lines.remove(&id);
            }
        }
    }

    /// Returns whether `columns` were not noted before. Text in columns loses its lines only in a
    /// layout, so one look at the text in them is enough for all reads until the next one.
    pub(crate) fn note_checked_columns(&mut self, columns: FragmentId) -> bool {
        !std::mem::replace(&mut self.extras_entry(columns).columns_checked, true)
    }

    pub fn inline_fragment_for_node(&self, node: NodeId) -> Option<FragmentId> {
        let rest = self.node_fragments.get(SlotKind::Inline, &node);
        rest.and_then(|&id| self.current(id))
            .or_else(|| self.current(*self.letter_fragments.get(&node)?))
            .or_else(|| self.split_parts(node).first().copied())
    }

    /// The fragment that holds what layout put in `id`, which reshaping may have moved. There is
    /// none once `id` left the tree, because its box was laid out again into another fragment.
    fn current(&self, id: FragmentId) -> Option<FragmentId> {
        follow(&self.replaced, id)
    }

    /// Whether reshaping the text around `id` took it out of the tree. Its box was laid out again
    /// into another fragment, which is the one to use.
    pub fn is_detached(&self, id: FragmentId) -> bool {
        matches!(self.replaced.get(&id), Some(None))
    }

    /// The box whose evicted text `id` stands in for a line of, if it is not a box of its own. An
    /// inline element gets one for each line that it is on, as long as the lines are not there.
    pub fn stand_in_owner(&self, id: FragmentId) -> Option<FragmentId> {
        let fragment = self.get(id)?;
        let owner = fragment.parent?;
        let is_same_box = self.get(owner)?.box_id == fragment.box_id;
        (is_same_box && fragment.node_id.is_some()).then_some(owner)
    }

    /// The fragment with the text of the box of `id`. A sticky box has a constraint in the slot for
    /// lines, so it keeps them in an unnamed child for the same box.
    pub fn text_fragment(&self, id: FragmentId) -> Option<FragmentId> {
        let fragment = self.get(id)?;
        if !matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
            return Some(id);
        }
        self.children(id).find(|&child| {
            self.get(child)
                .is_some_and(|child| child.node_id.is_none() && child.box_id == fragment.box_id)
        })
    }

    /// The fragment whose layout gives `id` its text. For the text of a sticky box that is the box
    /// itself, because laying it out makes both.
    pub(crate) fn text_owner(&self, id: FragmentId) -> FragmentId {
        let parent = self.get(id).and_then(|fragment| fragment.parent);
        let owner = parent.filter(|&parent| self.text_fragment(parent) == Some(id));
        owner.unwrap_or(id)
    }

    /// Every fragment with lines of `node`, in text order. There are several only for a text node
    /// whose first letter floats and for an inline element that blocks split.
    pub fn inline_fragments_for_node(&self, node: NodeId) -> impl Iterator<Item = FragmentId> + '_ {
        let letter = self.letter_fragments.get(&node).into_iter();
        let parts = self.split_parts(node);
        let single = self.node_fragments.get(SlotKind::Inline, &node);
        let single = single.filter(|_| parts.is_empty()).into_iter();
        let is_line = |id: &FragmentId| self.split_block_node(*id).is_none();
        let extra = self.inline_node_extra.get(&node).into_iter().flatten();
        letter
            .chain(single)
            .copied()
            .chain(parts.into_iter().filter(is_line))
            .chain(extra.copied())
            .filter_map(|id| self.current(id))
    }

    /// Record that `fragment` holds block children of the inline element `node`.
    pub fn register_split_block(&mut self, node: NodeId, fragment: FragmentId) {
        self.split_blocks.insert(fragment, node);
        self.register_split_part(node, fragment);
    }

    /// Where the border box of `from` is in the one of `container`, a fragment around it.
    pub fn offset_within(&self, from: FragmentId, container: FragmentId) -> Option<PhysicalPoint> {
        let mut offset = PhysicalPoint::default();
        let mut current = from;
        while current != container {
            let fragment = self.get(current)?;
            offset.x += fragment.border_rect.x;
            offset.y += fragment.border_rect.y;
            current = fragment.parent?;
        }
        Some(offset)
    }

    /// The parts of the inline element `node`, if blocks split it.
    #[inline]
    pub fn split_parts(&self, node: NodeId) -> SmallVec<[FragmentId; 4]> {
        if !self.node_extra_nodes.contains(node.index()) {
            return SmallVec::new();
        }
        let parts = self.split_parts.get(&node).into_iter().flatten();
        parts.filter_map(|&id| self.current(id)).collect()
    }

    /// The inline element whose block children `fragment` holds.
    #[inline]
    pub fn split_block_node(&self, fragment: FragmentId) -> Option<NodeId> {
        if self.split_blocks.is_empty() {
            return None;
        }
        self.split_blocks.get(&fragment).copied()
    }

    /// The element that a hit on the box of `fragment` belongs to.
    pub(crate) fn hit_node(&self, fragment: FragmentId) -> Option<NodeId> {
        let node = self.get(fragment)?.node_id;
        node.or_else(|| self.split_block_node(fragment))
    }

    /// The floated first letter in the same block as `fragment`. Lines beside it start at its
    /// edge, yet their fragment also covers the letter.
    pub fn floated_letter_beside(&self, fragment: &Fragment) -> Option<FragmentId> {
        let is_beside = |id: &FragmentId| {
            self.get(*id)
                .is_some_and(|letter| letter.parent == fragment.parent)
        };
        let letters = self.letter_fragments.values();
        letters.filter_map(|&id| self.current(id)).find(is_beside)
    }

    /// Add `marks` to the ancestors of `id`, stopping where they already have them.
    pub(crate) fn add_subtree_marks_above(&mut self, id: FragmentId, marks: u32) {
        let mut current = self.get(id).and_then(|f| f.parent);
        while let Some(f) = current.and_then(|id| self.get_mut(id)) {
            if f.subtree_marks() & marks == marks {
                break;
            }
            f.add_subtree_marks(marks);
            current = f.parent;
        }
    }

    /// Add the marks that `id` holds to its ancestors, stopping where they have them.
    pub(crate) fn marks_above(&mut self, id: FragmentId) {
        let marks = self.get(id).map_or(0, |f| f.subtree_marks());
        if marks != 0 {
            self.add_subtree_marks_above(id, marks);
        }
    }

    /// Set the payload of `id` and add the marks it gives to its ancestors.
    pub(crate) fn set_payload_above(&mut self, id: FragmentId, payload: FragmentPayload) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_payload(payload);
        }
        self.marks_above(id);
    }

    pub(crate) fn keep_pending(&mut self, id: FragmentId, pending: Vec<OofCandidate>) {
        self.pending_oofs.insert(id, pending);
    }

    pub(crate) fn pending(&self, id: FragmentId) -> Option<&[OofCandidate]> {
        self.pending_oofs.get(&id).map(Vec::as_slice)
    }

    pub(crate) fn keep_left_floats(&mut self, id: FragmentId, floats: LeftFloats) {
        self.left_floats.insert(id, floats);
    }

    pub(crate) fn left_floats(&self, id: FragmentId) -> Option<&LeftFloats> {
        self.left_floats.get(&id)
    }

    pub(crate) fn set_field_text(&mut self, id: FragmentId, text: Rc<FieldText>) {
        self.extras_entry(id).field_text = Some(text);
    }

    pub fn field_text(&self, id: FragmentId) -> Option<&Rc<FieldText>> {
        self.extras_of(id)
            .and_then(|record| record.field_text.as_ref())
    }

    pub(crate) fn field_text_mut(&mut self, id: FragmentId) -> Option<&mut Rc<FieldText>> {
        self.extras
            .get_mut(&id)
            .and_then(|record| record.field_text.as_mut())
    }

    /// The fields that can scroll down. A page has few of them, however many inputs it has.
    /// Nothing else has lines that a scroll offset can miss.
    pub(crate) fn textareas(&self) -> impl Iterator<Item = FragmentId> + '_ {
        self.extras.iter().filter_map(|(&id, record)| {
            let text = record.field_text.as_ref()?;
            text.is_multiline().then_some(id)
        })
    }

    /// The fragment of the text field `node` and the text in it.
    /// This is `None` for every other node.
    pub fn field_of(&self, node: NodeId) -> Option<(FragmentId, &Rc<FieldText>)> {
        let mut ids = self.fragments_for_node(node).iter();
        ids.find_map(|&id| Some((id, self.field_text(id)?)))
    }

    pub(crate) fn has_left_floats(&self) -> bool {
        !self.left_floats.is_empty()
    }

    /// Give the fragments the ids that their boxes have in a new box tree. A box without one keeps
    /// the old id, which nothing reads: no cached layout is left of it or of a box around it.
    pub(crate) fn renumber_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        for index in 0..self.fragments.len() as u32 {
            if let Some(fragment) = self.fragments.get_mut(index) {
                fragment.box_id = new_id(fragment.box_id).unwrap_or(fragment.box_id);
            }
        }
        for item in self.line_items.iter_mut() {
            match item {
                LineItem::TextRun { generated_by, .. }
                | LineItem::InlineBoxDecoration { generated_by, .. } => {
                    *generated_by = generated_by.map(|id| new_id(id).unwrap_or(id));
                }
                LineItem::AtomicBox { .. } => {}
            }
        }
        self.pending_oofs
            .retain(|_, pending| renumber_pending(pending, &new_id));
        self.flows.retain(|_, flow| flow.renumber(&new_id));
        for block in self.freed_blocks.values_mut() {
            block.renumber(&new_id);
        }
    }

    /// Move the content of `new_id` into `old_id`, which keeps its box as its container left it.
    /// Inline nodes find it through `replaced`, as correcting them visits the whole page each time.
    pub fn replace_fragment_content(&mut self, old_id: FragmentId, new_id: FragmentId) {
        if old_id == new_id {
            return;
        }
        let (Some(old), Some(new)) = (self.get(old_id).copied(), self.get(new_id).copied()) else {
            return;
        };
        let old_ink = old.ink_overflow(self);
        let had_children = old.first_child.is_some() || new.first_child.is_some();
        // Columns cut their text elsewhere once it has lines, so what reached out of them before
        // does not count. Any other text overflows as it did, and can now also paint outside.
        let is_columns = matches!(new.payload(), FragmentPayload::Columns(_));
        let (mut ink, mut scroll) = if is_columns {
            (old.border_local(), old.border_size())
        } else {
            (old.ink_overflow(self), old.scroll_overflow(self))
        };
        if new.flags & FLAG_CUSTOM_INK != 0 {
            let inks = [ink, new.ink_overflow(self)].into_iter();
            ink = crate::query::union_rects(inks).unwrap_or(ink);
        }
        if new.flags & FLAG_CUSTOM_SCROLL != 0 {
            let size = new.scroll_overflow(self);
            scroll.width = scroll.width.max(size.width);
            scroll.height = scroll.height.max(size.height);
        }
        self.detach_child_subtree(old.first_child);
        self.line_epoch = self.line_epoch.wrapping_add(1);
        if let Some(slot) = self.get_mut(old_id) {
            slot.first_child = new.first_child;
            slot.first_baseline = new.first_baseline;
            slot.last_baseline = new.last_baseline;
            slot.set_baseline_in_children(new.baseline_in_children());
            let was_sticky = matches!(old.payload(), FragmentPayload::Sticky(_));
            slot.remove_subtree_marks(SUBTREE_MARKS);
            // A sticky box has its constraint here and not its text. The old one is right, since
            // the container of the new one was not there to resolve it against.
            if was_sticky {
                slot.add_subtree_marks(SUBTREE_STICKY);
            } else {
                slot.set_payload(new.payload());
            }
            slot.add_subtree_marks(new.subtree_marks());
        }
        self.add_subtree_marks_above(old_id, new.subtree_marks());
        self.set_ink_overflow(old_id, ink);
        self.set_scroll_overflow(old_id, scroll);
        let became_sticky = matches!(new.payload(), FragmentPayload::Sticky(_))
            && !matches!(old.payload(), FragmentPayload::Sticky(_));
        if became_sticky || ink.y != old_ink.y || ink.height != old_ink.height {
            // The bands that paint keeps for its ancestors are wrong too.
            self.paint_stale = None;
        } else {
            self.note_paint_stale([old_id].into_iter());
        }
        // Only its own child spans went stale, unless its band grew and its ancestors' too.
        if had_children && ink == old_ink {
            if let Some(index) = self.child_index.get_mut() {
                index.forget_one(old_id);
            }
        } else if had_children {
            self.invalidate_child_index();
        }
        let mut child = self.get(old_id).and_then(|f| f.first_child);
        while let Some(child_id) = child {
            let next = self.get(child_id).and_then(|f| f.next_sibling);
            if let Some(c) = self.get_mut(child_id) {
                c.parent = Some(old_id);
            }
            self.marks_above(child_id);
            child = next;
        }
        if self.stand_in_parents.contains(new_id.index()) {
            self.stand_in_parents.insert(old_id.index());
        } else {
            self.stand_in_parents.remove(old_id.index());
        }
        self.unregister_node(new.node_id, new_id);
        self.transforms.remove(&new_id);
        self.mark_flag(new_id, FLAG_HAS_TRANSFORM, false);
        self.remove_perspective(new_id);
        self.split_blocks.remove(&new_id);
        self.evicted_layouts.remove(new_id);
        self.evicted_shifts.remove(&new_id);
        self.partial_lines.remove(&new_id);
        self.evicted_lines.remove(&new_id);
        self.left_floats.remove(&new_id);
        self.replaced.insert(new_id, Some(old_id));
    }

    fn detach_child_subtree(&mut self, first: Option<FragmentId>) {
        let mut stack: Vec<FragmentId> = Vec::new();
        let mut child = first;
        while let Some(id) = child {
            stack.push(id);
            child = self.get(id).and_then(|f| f.next_sibling);
        }
        while let Some(id) = stack.pop() {
            let (node, first_child) = match self.get(id) {
                Some(fragment) => (fragment.node_id, fragment.first_child),
                None => (None, None),
            };
            self.unregister_node(node, id);
            let mut grandchild = first_child;
            while let Some(next_id) = grandchild {
                stack.push(next_id);
                grandchild = self.get(next_id).and_then(|f| f.next_sibling);
            }
            self.transforms.remove(&id);
            self.mark_flag(id, FLAG_HAS_TRANSFORM, false);
            self.remove_perspective(id);
            self.split_blocks.remove(&id);
            self.evicted_layouts.remove(id);
            self.evicted_shifts.remove(&id);
            self.partial_lines.remove(&id);
            self.evicted_lines.remove(&id);
            self.flows.remove(id);
            self.clear_extras(id, |record| record.field_text = None);
            self.replaced.insert(id, None);
        }
    }

    pub fn set_ink_overflow(&mut self, id: FragmentId, rect: PhysicalRect) {
        let Some(border_local) = self.get(id).map(Fragment::border_local) else {
            return;
        };
        if rect == border_local {
            if let Some(fragment) = self.fragments.get_mut(id.index()) {
                fragment.set_flag(FLAG_CUSTOM_INK, false);
            }
            return;
        }
        if self.get(id).map(|fragment| fragment.ink_overflow(self)) == Some(rect) {
            return;
        }
        if let Some(rare) = self.own_rare(id) {
            rare.ink_overflow = rect;
        }
        if let Some(fragment) = self.fragments.get_mut(id.index()) {
            fragment.set_flag(FLAG_CUSTOM_INK, true);
        }
    }

    pub fn set_scroll_overflow(&mut self, id: FragmentId, size: PhysicalSize) {
        let Some(border_size) = self.get(id).map(Fragment::border_size) else {
            return;
        };
        if size == border_size {
            if let Some(fragment) = self.fragments.get_mut(id.index()) {
                fragment.set_flag(FLAG_CUSTOM_SCROLL, false);
            }
            return;
        }
        if self.get(id).map(|fragment| fragment.scroll_overflow(self)) == Some(size) {
            return;
        }
        if let Some(rare) = self.own_rare(id) {
            rare.scroll_overflow = size;
        }
        if let Some(fragment) = self.fragments.get_mut(id.index()) {
            fragment.set_flag(FLAG_CUSTOM_SCROLL, true);
        }
    }

    /// Link `child` after `last`, the last child of `parent`, or as its first child when `last`
    /// is `None`. Returns the new last child of `parent`.
    pub(crate) fn append_child_after(
        &mut self,
        parent: FragmentId,
        last: Option<FragmentId>,
        child: FragmentId,
    ) -> Option<FragmentId> {
        if self.get(parent).is_none() {
            return last;
        }
        let Some(fragment) = self.get_mut(child) else {
            return last;
        };
        fragment.parent = Some(parent);
        fragment.next_sibling = None;
        if let Some(last) = last {
            if let Some(sibling) = self.get_mut(last) {
                sibling.next_sibling = Some(child);
            }
        }
        if last.is_none() {
            if let Some(parent_fragment) = self.get_mut(parent) {
                parent_fragment.first_child = Some(child);
            }
        }
        self.marks_above(child);
        Some(child)
    }
    /// Link `child` at the end of the children of `parent`. A caller that appends many children
    /// of one parent keeps the end itself and calls `append_child_after`.
    pub fn append_child(&mut self, parent: FragmentId, child: FragmentId) {
        let Some(last) = self.last_child_of(parent) else {
            return;
        };
        let _ = self.append_child_after(parent, last, child);
    }
    /// The last child of `parent`, or `None` when it has none or does not exist.
    pub(crate) fn last_child_of(&self, parent: FragmentId) -> Option<Option<FragmentId>> {
        let mut child = self.get(parent)?.first_child;
        let mut last = None;
        while let Some(id) = child {
            last = Some(id);
            child = self.get(id).and_then(|fragment| fragment.next_sibling);
        }
        Some(last)
    }
    /// Relink `parent` to exactly `children`, so a caller that merges fragments between its
    /// siblings pays one pass instead of a search through the list for each of them.
    pub fn set_children(&mut self, parent: FragmentId, children: &[FragmentId]) {
        let Some(fragment) = self.get_mut(parent) else {
            return;
        };
        fragment.first_child = None;
        let mut last = None;
        for &child in children {
            last = self.append_child_after(parent, last, child);
        }
    }
    pub fn prepend_child(&mut self, parent: FragmentId, child: FragmentId) {
        let Some(first_child) = self.get(parent).and_then(|fragment| fragment.first_child) else {
            self.append_child(parent, child);
            return;
        };
        let Some(fragment) = self.get_mut(child) else {
            return;
        };
        fragment.parent = Some(parent);
        fragment.next_sibling = Some(first_child);
        if let Some(parent_fragment) = self.get_mut(parent) {
            parent_fragment.first_child = Some(child);
        }
        self.marks_above(child);
    }
    #[inline]
    pub fn get(&self, id: FragmentId) -> Option<&Fragment> {
        self.fragments.get(id.index())
    }
    #[inline]
    pub fn get_mut(&mut self, id: FragmentId) -> Option<&mut Fragment> {
        self.fragments.get_mut(id.index())
    }
    /// Move `next`, the newest fragment of its node, behind `id`, which it continues.
    pub(crate) fn order_continuation(&mut self, id: FragmentId, next: FragmentId) {
        let node = self.get(next).and_then(|fragment| fragment.node_id);
        let list = node.and_then(|node| self.node_extra_fragments.get_mut(&node));
        let Some(list) = list.filter(|list| list.last() == Some(&next)) else {
            return;
        };
        if let Some(at) = list.iter().rposition(|&fragment| fragment == id) {
            list[at + 1..].rotate_right(1);
        }
    }

    pub fn fragments_for_node(&self, node: NodeId) -> &[FragmentId] {
        if self.node_extra_nodes.contains(node.index()) {
            if let Some(list) = self.node_extra_fragments.get(&node) {
                return list.as_slice();
            }
        }
        self.node_fragments
            .get(SlotKind::First, &node)
            .map_or(&[], std::slice::from_ref)
    }
    pub(crate) fn note_wide_spans(&mut self, nodes: &[NodeId]) {
        self.wide_spans.extend(nodes);
    }
    pub(crate) fn is_wide_span(&self, node: NodeId) -> bool {
        self.wide_spans.contains(&node)
    }
    /// Take over the wide spans of the tree that this one copied fragments from. One that is no
    /// longer wide can be among them, which costs a layout but never leaves a wrong rect.
    pub(crate) fn keep_wide_spans(&mut self, old: &Self, is_live: impl Fn(NodeId) -> bool) {
        let kept = old.wide_spans.iter().copied();
        self.wide_spans.extend(kept.filter(|&node| is_live(node)));
    }
    pub fn set_root(&mut self, id: FragmentId) {
        self.root = Some(id);
    }
    pub(crate) fn set_viewport(&mut self, size: PhysicalSize) {
        self.viewport = size;
    }
    /// The size of the viewport that the page was laid out for.
    pub fn viewport(&self) -> PhysicalSize {
        self.viewport
    }
    pub fn child_index(&self) -> &crate::child_index::ChildIndex {
        self.child_index
            .get_or_init(|| crate::child_index::ChildIndex::of_tree(self))
    }

    pub(crate) fn invalidate_child_index(&mut self) {
        self.child_index = std::cell::OnceCell::new();
        self.paint_stale = None;
    }

    /// Past this many changed fragments, paint indexes the whole page again.
    const MAX_PAINT_STALE: usize = 256;

    pub(crate) fn note_paint_stale(&mut self, ids: impl ExactSizeIterator<Item = FragmentId>) {
        if let Some(stale) = &mut self.paint_stale {
            if stale.len() + ids.len() > Self::MAX_PAINT_STALE {
                self.paint_stale = None;
            } else {
                stale.extend(ids);
            }
        }
    }

    /// Write the rounded rect of `id`. A changed fragment that also moved gives its parent a new
    /// band, so paint cannot keep its index.
    pub(crate) fn place_rounded(&mut self, id: FragmentId, rect: PhysicalRect) -> bool {
        let Some(fragment) = self.get_mut(id) else {
            return false;
        };
        let old = std::mem::replace(&mut fragment.border_rect, rect);
        let has_new_band = old.y != rect.y || old.height != rect.height;
        if has_new_band
            && self
                .paint_stale
                .as_ref()
                .is_some_and(|ids| ids.contains(&id))
        {
            self.paint_stale = None;
        }
        true
    }

    pub fn root(&self) -> Option<FragmentId> {
        self.root
    }
    pub fn children(&self, id: FragmentId) -> FragmentChildren<'_> {
        let first = self.get(id).and_then(|fragment| fragment.first_child);
        FragmentChildren {
            tree: self,
            next: first,
        }
    }
    pub fn len(&self) -> usize {
        self.fragments.live_count()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn subtree_flags(&self, root: FragmentId) -> u32 {
        let mut flags = 0u32;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(fragment) = self.get(id) else {
                continue;
            };
            if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
                flags |= SubtreeFlags::CONTAINS_STICKY;
            }
            if fragment.is_float() {
                flags |= SubtreeFlags::CONTAINS_UNCONTAINED_FLOAT;
            }
            stack.extend(self.children(id));
        }
        flags
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FragmentMark {
    alloc_order: usize,
    rare: usize,
    edges: usize,
    lines: usize,
    line_items: usize,
    glyphs: usize,
    sticky: usize,
    grid: usize,
    columns: usize,
    inline_log: usize,
}

#[cfg(test)]
mod tests;
