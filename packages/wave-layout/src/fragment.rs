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
#[cfg(test)]
thread_local! {
    pub(crate) static FREE_VISITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    pub(crate) static OVERFLOW_TAKES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

use std::hash::Hasher;
use std::rc::Rc;

use wave_dom::arena::ChunkedArena;
use wave_dom::NodeId;
use wave_text::shape::ShapedGlyph;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use smallvec::SmallVec;

use crate::context::{ConstraintSpace, MarginStrut, OofCandidate, SharedSpaces};
use crate::fc::block_flow::BlockFlow;
use crate::fc::replay::{copy_pending, renumber_pending, LeftFloats};
use crate::field_text::FieldText;
use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::sort::sort_keyed;
use crate::{BoxId, DenseBits, FragmentId};

pub use layout_cache::LayoutCache;
pub(crate) use look::Look;

const _: () = assert!(std::mem::size_of::<Fragment>() == 60);
const _: () = assert!(std::mem::size_of::<Option<BoxId>>() == 4);
const _: () = assert!(std::mem::size_of::<Option<FragmentId>>() == 4);
const _: () = assert!(std::mem::size_of::<Option<NodeId>>() == 4);
const _: () = assert!(std::mem::size_of::<FragmentGlyph>() == 20);
const _: () = assert!(std::mem::size_of::<FragmentRare>() <= 80);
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

/// Cold fragment fields stored out of line so `Fragment` fits one cache line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FragmentRare {
    pub padding: PhysicalEdges,
    pub border: PhysicalEdges,
    pub margin: PhysicalEdges,
    pub ink_overflow: PhysicalRect,
    pub scroll_overflow: PhysicalSize,
    pub z_index: Option<i32>,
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

    /// Whether this is a block whose children were freed.
    #[inline]
    pub fn is_freed_block(&self) -> bool {
        self.flags & FLAG_FREED_BLOCK != 0
    }

    #[inline]
    pub(crate) fn set_freed_block(&mut self, value: bool) {
        self.set_flag(FLAG_FREED_BLOCK, value);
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
        self.flags &= !PAYLOAD_MASK;
        self.payload_a = 0;
        self.payload_b = 0;
        let kind = match payload {
            FragmentPayload::None => PAYLOAD_NONE,
            FragmentPayload::LineRange { start, len } => {
                self.payload_a = start;
                self.payload_b = len;
                PAYLOAD_LINE_RANGE
            }
            FragmentPayload::EvictedInline { line_count } => {
                self.payload_a = line_count;
                PAYLOAD_EVICTED_INLINE
            }
            FragmentPayload::Sticky(index) => {
                self.payload_a = index;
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
            .map_or_else(PhysicalEdges::default, |rare| rare.padding)
    }

    #[inline]
    pub fn border(&self, tree: &FragmentTree) -> PhysicalEdges {
        self.rare(tree)
            .map_or_else(PhysicalEdges::default, |rare| rare.border)
    }

    #[inline]
    pub fn margin(&self, tree: &FragmentTree) -> PhysicalEdges {
        self.rare(tree)
            .map_or_else(PhysicalEdges::default, |rare| rare.margin)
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

/// Slots per dense node chunk, one bit of a `u64` each. A chunk lives while a slot of it is in use:
/// the nodes of freed blocks are next to each other, so most of a long page has no chunks.
const NODE_CHUNK_SHIFT: u32 = 6;
const NODE_CHUNK_LEN: usize = 1 << NODE_CHUNK_SHIFT;
const NODE_CHUNK_MASK: usize = NODE_CHUNK_LEN - 1;

/// Which of the two per-node fragment tables a slot belongs to: the first fragment of a node that
/// has a box, or the fragment of text and inline elements.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum SlotKind {
    First,
    Inline,
}

/// One chunk of nodes: the fragment and generation of each slot, and bits for the slots in use and
/// for their kind.
#[derive(Debug)]
struct NodeChunk {
    fragments: [Option<FragmentId>; NODE_CHUNK_LEN],
    generations: [u8; NODE_CHUNK_LEN],
    kinds: u64,
    used: u64,
}

impl NodeChunk {
    fn new() -> Box<Self> {
        Box::new(Self {
            fragments: [None; NODE_CHUNK_LEN],
            generations: [0; NODE_CHUNK_LEN],
            kinds: 0,
            used: 0,
        })
    }

    fn kind(&self, slot: usize) -> SlotKind {
        if self.kinds & (1u64 << slot) == 0 {
            return SlotKind::First;
        }
        SlotKind::Inline
    }

    fn take(&mut self, slot: usize) -> Option<FragmentId> {
        self.used &= !(1u64 << slot);
        self.generations[slot] = 0;
        self.fragments[slot].take()
    }
}

/// One fragment per node and kind, indexed by `NodeId::index()`. `overflow` holds the second kind
/// of a node that has both and `NodeId::OVERFLOW`; a slot keeps its generation, so stale ids miss.
#[derive(Debug, Default)]
struct DenseNodeFragments {
    chunks: Vec<Option<Box<NodeChunk>>>,
    overflow: FxHashMap<(SlotKind, u32), (u8, FragmentId)>,
    count: usize,
}

impl DenseNodeFragments {
    #[inline]
    fn get(&self, kind: SlotKind, node: &NodeId) -> Option<&FragmentId> {
        if *node != NodeId::OVERFLOW {
            let index = node.index() as usize;
            let chunk = self
                .chunks
                .get(index >> NODE_CHUNK_SHIFT)
                .and_then(|entry| entry.as_deref());
            if let Some(chunk) = chunk {
                let slot = index & NODE_CHUNK_MASK;
                if chunk.fragments[slot].is_some()
                    && chunk.generations[slot] == node.generation()
                    && chunk.kind(slot) == kind
                {
                    return chunk.fragments[slot].as_ref();
                }
            }
        }
        if self.overflow.is_empty() {
            return None;
        }
        self.overflow_get(kind, node)
    }

    #[cold]
    #[inline(never)]
    fn overflow_get(&self, kind: SlotKind, node: &NodeId) -> Option<&FragmentId> {
        let (generation, id) = self.overflow.get(&(kind, node.index()))?;
        (*generation == node.generation()).then_some(id)
    }

    fn insert(&mut self, kind: SlotKind, node: NodeId, id: FragmentId) -> Option<FragmentId> {
        let index = node.index() as usize;
        let chunk_index = index >> NODE_CHUNK_SHIFT;
        let slot = index & NODE_CHUNK_MASK;
        let generation = node.generation();
        if node != NodeId::OVERFLOW {
            if self.chunks.len() <= chunk_index {
                self.chunks.resize_with(chunk_index + 1, || None);
            }
            let mut old = None;
            if let Some(chunk) = self.chunks[chunk_index].as_deref_mut() {
                let fragment = chunk.fragments[slot];
                let old_generation = chunk.generations[slot];
                let old_kind = chunk.kind(slot);
                if fragment.is_some() && old_generation == generation && old_kind == kind {
                    return chunk.fragments[slot].replace(id);
                }
                old = Some((fragment, old_generation, old_kind));
            }
            let (old, old_generation, old_kind) = old.unwrap_or((None, 0, SlotKind::First));
            if old.is_none() || old_generation != generation {
                // Free or another generation: the map gives up this kind and keeps the other.
                let previous = if self.overflow.is_empty() {
                    None
                } else {
                    self.overflow_take(kind, node)
                };
                if old.is_none() || old_kind != kind {
                    self.count += 1;
                }
                if let Some(old) = old.filter(|_| old_kind != kind) {
                    let key = (old_kind, index as u32);
                    self.overflow.insert(key, (old_generation, old));
                }
                if self.chunks[chunk_index].is_none() {
                    self.chunks[chunk_index] = Some(NodeChunk::new());
                }
                let Some(chunk) = self.chunks[chunk_index].as_deref_mut() else {
                    return previous;
                };
                let bit = 1u64 << slot;
                chunk.used |= bit;
                if kind == SlotKind::Inline {
                    chunk.kinds |= bit;
                } else {
                    chunk.kinds &= !bit;
                }
                chunk.generations[slot] = generation;
                chunk.fragments[slot] = Some(id);
                return previous;
            }
        }
        // The node has both kinds, or is `OVERFLOW`: this kind is held in the map.
        let before = self.overflow.insert((kind, index as u32), (generation, id));
        self.count += usize::from(before.is_none());
        before
            .filter(|(stored, _)| *stored == generation)
            .map(|(_, old)| old)
    }

    fn remove(&mut self, kind: SlotKind, node: &NodeId) -> Option<FragmentId> {
        let index = node.index() as usize;
        if *node != NodeId::OVERFLOW {
            if let Some(entry) = self.chunks.get_mut(index >> NODE_CHUNK_SHIFT) {
                let slot = index & NODE_CHUNK_MASK;
                let chunk = entry.as_deref_mut().filter(|chunk| {
                    chunk.fragments[slot].is_some()
                        && chunk.generations[slot] == node.generation()
                        && chunk.kind(slot) == kind
                });
                if let Some(chunk) = chunk {
                    let removed = chunk.take(slot);
                    if chunk.used == 0 {
                        *entry = None;
                    }
                    self.count -= 1;
                    return removed;
                }
            }
        }
        if self.overflow.is_empty() {
            return None;
        }
        let stored = self.overflow.get(&(kind, index as u32))?.0;
        if stored != node.generation() {
            return None;
        }
        self.overflow_take(kind, *node)
    }

    fn overflow_take(&mut self, kind: SlotKind, node: NodeId) -> Option<FragmentId> {
        #[cfg(test)]
        OVERFLOW_TAKES.with(|count| count.set(count.get() + 1));
        let (generation, id) = self.overflow.remove(&(kind, node.index()))?;
        self.count -= 1;
        (generation == node.generation()).then_some(id)
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.overflow.clear();
        self.count = 0;
    }

    fn len(&self) -> usize {
        self.count
    }

    fn reserve(&mut self, count: usize) {
        self.chunks.reserve(count.div_ceil(NODE_CHUNK_LEN));
    }

    fn shrink_to_fit(&mut self) {
        while matches!(self.chunks.last(), Some(None)) {
            self.chunks.pop();
        }
        self.chunks.shrink_to_fit();
        self.overflow.shrink_to_fit();
    }

    fn retain(&mut self, kind: SlotKind, mut keep: impl FnMut(&mut FragmentId) -> bool) {
        let mut count = 0usize;
        for entry in &mut self.chunks {
            let Some(chunk) = entry.as_deref_mut() else {
                continue;
            };
            let mut candidates = match kind {
                SlotKind::Inline => chunk.used & chunk.kinds,
                SlotKind::First => chunk.used & !chunk.kinds,
            };
            while candidates != 0 {
                let slot = candidates.trailing_zeros() as usize;
                candidates &= candidates - 1;
                if !chunk.fragments[slot].as_mut().is_some_and(&mut keep) {
                    chunk.take(slot);
                }
            }
            count += chunk.used.count_ones() as usize;
            if chunk.used == 0 {
                *entry = None;
            }
        }
        self.overflow
            .retain(|(entry_kind, _), (_, id)| *entry_kind != kind || keep(id));
        self.count = count + self.overflow.len();
    }

    fn iter(&self, kind: SlotKind) -> impl Iterator<Item = (NodeId, FragmentId)> + '_ {
        let dense = self
            .chunks
            .iter()
            .enumerate()
            .filter_map(|(chunk, entry)| Some((chunk * NODE_CHUNK_LEN, entry.as_deref()?)))
            .flat_map(move |(base, chunk)| {
                chunk
                    .fragments
                    .iter()
                    .zip(chunk.generations.iter())
                    .enumerate()
                    .filter(move |(slot, _)| chunk.kind(*slot) == kind)
                    .filter_map(move |(slot, (fragment, &generation))| {
                        let node = NodeId::from_parts((base + slot) as u32, generation)?;
                        Some((node, (*fragment)?))
                    })
            });
        let overflow =
            self.overflow
                .iter()
                .filter_map(move |(&(entry_kind, index), &(generation, id))| {
                    if entry_kind != kind {
                        return None;
                    }
                    NodeId::from_parts(index, generation).map(|node| (node, id))
                });
        dense.chain(overflow)
    }
}

/// One registration of a node with the fragment that holds its text, and the fragment it took
/// the place of. The log of them lets a rollback put the lookups back as they were.
#[derive(Clone, Copy, Debug)]
enum InlineChange {
    Line(NodeId, Option<FragmentId>),
    Extra(NodeId),
    Letter(NodeId, Option<FragmentId>),
    SplitPart(NodeId, Option<FragmentId>),
}

fn follow(
    replaced: &FxHashMap<FragmentId, Option<FragmentId>>,
    id: FragmentId,
) -> Option<FragmentId> {
    let mut current = id;
    while let Some(&moved) = replaced.get(&current) {
        current = moved?;
    }
    Some(current)
}

fn restore_entry(
    entries: &mut FxHashMap<NodeId, FragmentId>,
    node: NodeId,
    before: Option<FragmentId>,
) {
    match before {
        Some(fragment) => entries.insert(node, fragment),
        None => entries.remove(&node),
    };
}

fn remove_last<A>(lists: &mut FxHashMap<NodeId, SmallVec<A>>, node: NodeId) -> Option<FragmentId>
where
    A: smallvec::Array<Item = FragmentId>,
{
    let list = lists.get_mut(&node)?;
    let removed = list.pop();
    if list.is_empty() {
        lists.remove(&node);
    }
    removed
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
}

/// The latest record of cold data for one hash of it. Its owner may still change it, until another
/// fragment shares it. A stale entry is harmless, as a match is confirmed by comparing records.
#[derive(Clone, Copy, Debug)]
struct RareEntry {
    slot: u32,
    owner: Option<FragmentId>,
}

/// Hash of a record's content, with `-0.0` hashing as `0.0` like `PartialEq` treats it.
fn rare_hash(rare: &FragmentRare) -> u64 {
    let pair = |a: f32, b: f32| {
        let a = if a == 0.0 { 0 } else { a.to_bits() };
        let b = if b == 0.0 { 0 } else { b.to_bits() };
        (u64::from(a) << 32) | u64::from(b)
    };
    let words = [
        pair(rare.padding.top, rare.padding.right),
        pair(rare.padding.bottom, rare.padding.left),
        pair(rare.border.top, rare.border.right),
        pair(rare.border.bottom, rare.border.left),
        pair(rare.margin.top, rare.margin.right),
        pair(rare.margin.bottom, rare.margin.left),
        pair(rare.ink_overflow.x, rare.ink_overflow.y),
        pair(rare.ink_overflow.width, rare.ink_overflow.height),
        pair(rare.scroll_overflow.width, rare.scroll_overflow.height),
    ];
    let mut hash = FxHasher::default();
    for word in words {
        hash.write_u64(word);
    }
    let z_index = match rare.z_index {
        Some(z_index) => (u64::from(z_index as u32) << 1) | 1,
        None => 0,
    };
    hash.write_u64(z_index);
    hash.finish()
}

/// Entries of the undo log kept for the next mark once the last one closes.
const INLINE_LOG_KEEP: usize = 64;

/// Grow a vector of lines, items or glyphs in quarter steps of its length, so that a long page
/// does not hold twice the room of the text it has.
fn grow_text<T>(buf: &mut Vec<T>, extra: usize) {
    let need = buf.len() + extra;
    if need <= buf.capacity() {
        return;
    }
    let step = (buf.len() / 4).max(1024);
    buf.reserve_exact((buf.capacity() + step).max(need) - buf.len());
}

/// The cold fields of one fragment. A fragment keeps a record of these only when it has at least
/// one of them, so the tree pays for a single map of them and not one map for each kind.
#[derive(Debug, Default)]
struct FragmentExtras {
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
        self.perspective.is_none()
            && self.subgrid_baselines.is_none()
            && self.ruby_extents.is_none()
            && self.field_text.is_none()
            && self.anchor_link.is_none()
            && !self.columns_checked
    }
}

/// Grow a vector by an eighth of its length, at least 8 entries, so spare room stays small.
fn grow_small<T>(vec: &mut Vec<T>, extra: usize) {
    let need = vec.len() + extra;
    if need <= vec.capacity() {
        return;
    }
    let step = (vec.len() / 8).max(8);
    vec.reserve_exact((vec.capacity() + step).max(need) - vec.len());
}

/// An id that is a place in an arena.
pub(crate) trait ArenaId: Copy {
    fn slot(self) -> u32;
    fn from_slot(slot: u32) -> Option<Self>;
}

impl ArenaId for FragmentId {
    fn slot(self) -> u32 {
        self.index()
    }
    fn from_slot(slot: u32) -> Option<Self> {
        Self::from_index(slot)
    }
}

impl ArenaId for BoxId {
    fn slot(self) -> u32 {
        self.index()
    }
    fn from_slot(slot: u32) -> Option<Self> {
        Self::from_index(slot)
    }
}

/// A map from a fragment or box id to a value, in chunks of 256 arena slots. The ids are dense
/// arena indices, so a chunk and its slot find a value in two loads and no table is copied when
/// the page grows.
#[derive(Debug)]
pub(crate) struct ChunkedMap<V, K = FragmentId> {
    chunks: Vec<Option<Box<Chunk<V>>>>,
    /// How many entries are held, so `len` costs no walk over the chunks.
    len: usize,
    key: std::marker::PhantomData<K>,
}

impl<V, K> Default for ChunkedMap<V, K> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
            key: std::marker::PhantomData,
        }
    }
}

#[derive(Debug)]
struct Chunk<V> {
    /// The place in `entries` of each slot whose bit is set in `present`.
    index: [u8; 256],
    present: [u64; 4],
    /// The slot of each entry, so removal can fix the index of the entry it moved.
    slots: Vec<u8>,
    entries: Vec<V>,
}

impl<V> Chunk<V> {
    fn new() -> Self {
        Self {
            index: [0; 256],
            present: [0; 4],
            slots: Vec::new(),
            entries: Vec::new(),
        }
    }

    fn position(&self, slot: usize) -> Option<usize> {
        if self.present[slot >> 6] & (1u64 << (slot & 63)) == 0 {
            return None;
        }
        Some(self.index[slot] as usize)
    }

    /// Insert an entry, returning whether the slot was empty before.
    fn insert(&mut self, slot: u8, value: V) -> bool {
        if let Some(at) = self.position(slot as usize) {
            self.entries[at] = value;
            return false;
        }
        let at = self.entries.len();
        grow_small(&mut self.entries, 1);
        grow_small(&mut self.slots, 1);
        self.entries.push(value);
        self.slots.push(slot);
        self.index[slot as usize] = at as u8;
        self.present[(slot as usize) >> 6] |= 1u64 << (slot & 63);
        true
    }

    fn remove(&mut self, slot: u8) -> Option<V> {
        let at = self.position(slot as usize)?;
        self.present[(slot as usize) >> 6] &= !(1u64 << (slot & 63));
        let removed = self.entries.swap_remove(at);
        self.slots.swap_remove(at);
        if let Some(&moved) = self.slots.get(at) {
            self.index[moved as usize] = at as u8;
        }
        Some(removed)
    }

    fn iter(&self) -> impl Iterator<Item = (u8, &V)> {
        self.slots.iter().copied().zip(self.entries.iter())
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = (u8, &mut V)> {
        self.slots.iter().copied().zip(self.entries.iter_mut())
    }
}

/// The chunk at `chunk_index`, made when it is missing.
fn chunk_mut<V>(chunks: &mut Vec<Option<Box<Chunk<V>>>>, chunk_index: usize) -> &mut Chunk<V> {
    if chunk_index >= chunks.len() {
        let extra = chunk_index + 1 - chunks.len();
        grow_small(chunks, extra);
        chunks.resize_with(chunk_index + 1, || None);
    }
    chunks[chunk_index].get_or_insert_with(|| Box::new(Chunk::new()))
}

impl<V, K: ArenaId> ChunkedMap<V, K> {
    pub(crate) fn get(&self, id: K) -> Option<&V> {
        let slot = id.slot();
        let chunk = self.chunks.get((slot >> 8) as usize)?.as_deref()?;
        let at = chunk.position((slot & 255) as usize)?;
        chunk.entries.get(at)
    }

    pub(crate) fn get_mut(&mut self, id: K) -> Option<&mut V> {
        let slot = id.slot();
        let chunk = self.chunks.get_mut((slot >> 8) as usize)?.as_mut()?;
        let at = chunk.position((slot & 255) as usize)?;
        chunk.entries.get_mut(at)
    }

    pub(crate) fn contains_key(&self, id: K) -> bool {
        self.get(id).is_some()
    }

    /// The value of `id`, made with `V::default` when the map has none for it.
    pub(crate) fn get_or_default(&mut self, id: K) -> &mut V
    where
        V: Default,
    {
        let slot = id.slot();
        let slot_in_chunk = (slot & 255) as u8;
        let chunk = chunk_mut(&mut self.chunks, (slot >> 8) as usize);
        if chunk.position(slot_in_chunk as usize).is_none() {
            chunk.insert(slot_in_chunk, V::default());
            self.len += 1;
        }
        let at = chunk
            .position(slot_in_chunk as usize)
            .expect("the slot is there");
        &mut chunk.entries[at]
    }

    pub(crate) fn insert(&mut self, id: K, value: V) {
        let slot = id.slot();
        let added =
            chunk_mut(&mut self.chunks, (slot >> 8) as usize).insert((slot & 255) as u8, value);
        if added {
            self.len += 1;
        }
    }

    pub(crate) fn remove(&mut self, id: K) -> Option<V> {
        let slot = id.slot();
        let chunk_index = (slot >> 8) as usize;
        let chunk = self.chunks.get_mut(chunk_index)?.as_mut()?;
        let removed = chunk.remove((slot & 255) as u8)?;
        if chunk.entries.is_empty() {
            self.chunks[chunk_index] = None;
        }
        self.len -= 1;
        Some(removed)
    }

    /// Every entry, in chunk order. A chunk that holds none has given its memory back.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (K, &V)> + '_ {
        self.chunks
            .iter()
            .enumerate()
            .flat_map(|(chunk_index, chunk)| {
                let base = (chunk_index as u32) << 8;
                chunk.as_ref().into_iter().flat_map(move |chunk| {
                    chunk.iter().map(move |(slot, value)| {
                        let index = base + u32::from(slot);
                        let id = K::from_slot(index).expect("a stored slot has an id");
                        (id, value)
                    })
                })
            })
    }

    /// Every entry, in chunk order, with its value to change.
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (K, &mut V)> + '_ {
        self.chunks
            .iter_mut()
            .enumerate()
            .flat_map(|(chunk_index, chunk)| {
                let base = (chunk_index as u32) << 8;
                chunk.iter_mut().flat_map(move |chunk| {
                    chunk.iter_mut().map(move |(slot, value)| {
                        let index = base + u32::from(slot);
                        let id = K::from_slot(index).expect("a stored slot has an id");
                        (id, value)
                    })
                })
            })
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = K> + '_ {
        self.iter().map(|(id, _)| id)
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(test)]
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.iter().flatten().count()
    }

    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        let chunks = self.chunks.iter().flatten().map(|chunk| {
            let entries = chunk.entries.capacity() * std::mem::size_of::<V>();
            std::mem::size_of::<Chunk<V>>() + chunk.slots.capacity() + entries
        });
        self.chunks.capacity() * std::mem::size_of::<usize>() + chunks.sum::<usize>()
    }

    /// Take every entry out. Each chunk goes as soon as it was read, so moving them to another
    /// map does not need the memory of both.
    pub(crate) fn into_entries(self) -> impl Iterator<Item = (K, V)> {
        let chunks = (0u32..).step_by(256).zip(self.chunks);
        chunks.flat_map(|(base, chunk)| {
            chunk.into_iter().flat_map(move |chunk| {
                let entries = chunk.slots.into_iter().zip(chunk.entries);
                entries.map(move |(slot, value)| {
                    let id = K::from_slot(base + u32::from(slot)).expect("a stored slot has an id");
                    (id, value)
                })
            })
        })
    }

    /// Keep only the entries that `keep` accepts, freeing a chunk that it empties.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(K, &mut V) -> bool) {
        let mut removed = 0;
        for chunk_index in 0..self.chunks.len() {
            let base = (chunk_index as u32) << 8;
            let Some(chunk) = self.chunks[chunk_index].as_mut() else {
                continue;
            };
            let mut at = 0;
            while at < chunk.entries.len() {
                let slot = chunk.slots[at];
                let index = base + u32::from(slot);
                let id = K::from_slot(index).expect("a stored slot has an id");
                if keep(id, &mut chunk.entries[at]) {
                    at += 1;
                    continue;
                }
                chunk.remove(slot);
                removed += 1;
            }
            if chunk.entries.is_empty() {
                self.chunks[chunk_index] = None;
            }
        }
        self.len -= removed;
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
    lines: Vec<LineBox>,
    line_items: Vec<LineItem>,
    shaped_glyphs: Vec<FragmentGlyph>,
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
    inline_node_extra: FxHashMap<NodeId, SmallVec<[FragmentId; 2]>>,
    inline_extra_seen: FxHashSet<(NodeId, FragmentId)>,
    inline_log: Vec<InlineChange>,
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
    freed_dirty: bool,
    /// Reused scratch for freeing blocks: the ids to free, the nodes walked and their marks.
    freed_scratch: Vec<FragmentId>,
    walk_scratch: Vec<NodeId>,
    stand_in_marks: DenseBits,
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

/// Shrink a vector only when it holds more than an eighth of spare room, since copying it
/// costs about as much as the memory that it gives back.
fn trim<T>(vec: &mut Vec<T>) {
    if vec.capacity() > vec.len() + vec.len() / 8 {
        vec.shrink_to_fit();
    }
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
        self.rare_index.shrink_to_fit();
        trim(&mut self.lines);
        trim(&mut self.line_items);
        trim(&mut self.shaped_glyphs);
        trim(&mut self.alloc_order);
        trim(&mut self.inline_log);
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
        self.rare.reserve(room(other.rare.len()));
        self.lines.reserve(room(other.lines.len()));
        self.line_items.reserve(room(other.line_items.len()));
        self.shaped_glyphs.reserve(room(other.shaped_glyphs.len()));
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
            let rare = FragmentRare {
                padding: init.padding,
                border: init.border,
                margin: init.margin,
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
    /// Give a new fragment its cold data. Boxes of one style mostly have the same, and then they
    /// share the record, which nothing may change from there on.
    fn put_rare(&mut self, id: FragmentId, rare: FragmentRare) {
        if let Some((slot, owner)) = self.rare_changed.take() {
            self.index_rare(slot, owner);
        }
        let cached = self
            .rare_last
            .and_then(|hash| self.rare_index.get(&hash).map(|entry| (hash, *entry)));
        let (hash, entry) = match cached {
            Some((hash, entry)) if self.rare.get(entry.slot as usize) == Some(&rare) => {
                (hash, entry)
            }
            _ => {
                let hash = rare_hash(&rare);
                let Some(entry) = self.rare_index.get(&hash).copied() else {
                    self.push_rare(id, rare, hash);
                    return;
                };
                if self.rare.get(entry.slot as usize) != Some(&rare) {
                    self.push_rare(id, rare, hash);
                    return;
                }
                (hash, entry)
            }
        };
        if let Some(owner) = entry.owner.and_then(|owner| self.get_mut(owner)) {
            owner.set_flag(FLAG_OWNS_RARE, false);
        }
        if let Some(stored) = self.rare_index.get_mut(&hash) {
            stored.owner = None;
        }
        if let Some(fragment) = self.get_mut(id) {
            fragment.rare_idx = entry.slot;
        }
        self.rare_last = Some(hash);
    }
    /// Index a slot whose owner may have changed it. Old entries stay, as a match compares records.
    fn index_rare(&mut self, slot: u32, id: FragmentId) {
        let Some(rare) = self.rare.get(slot as usize).copied() else {
            return;
        };
        let Some(fragment) = self.get(id) else {
            return;
        };
        if fragment.flags & FLAG_OWNS_RARE == 0 || fragment.rare_idx != slot {
            return;
        }
        let hash = rare_hash(&rare);
        self.rare_index.insert(
            hash,
            RareEntry {
                slot,
                owner: Some(id),
            },
        );
        self.rare_last = Some(hash);
    }
    fn push_rare(&mut self, id: FragmentId, rare: FragmentRare, hash: u64) {
        let Ok(slot) = u32::try_from(self.rare.len()) else {
            return;
        };
        if slot == NO_RARE {
            return;
        }
        self.rare.push(rare);
        let owner = Some(id);
        self.rare_index.insert(hash, RareEntry { slot, owner });
        self.rare_last = Some(hash);
        if let Some(fragment) = self.get_mut(id) {
            fragment.rare_idx = slot;
            fragment.set_flag(FLAG_OWNS_RARE, true);
        }
    }
    /// The cold data of a fragment to write to. A record that others have too stays as it is, and
    /// the fragment gets one of its own.
    fn own_rare(&mut self, id: FragmentId) -> Option<&mut FragmentRare> {
        let fragment = self.get(id)?;
        if fragment.flags & FLAG_OWNS_RARE == 0 {
            let rare = fragment.rare(self).copied().unwrap_or_default();
            let hash = rare_hash(&rare);
            self.push_rare(id, rare, hash);
        }
        let slot = self.get(id)?.rare_idx;
        if let Some((old_slot, old_id)) = self.rare_changed.take() {
            if old_slot != slot {
                self.index_rare(old_slot, old_id);
            }
        }
        self.rare_changed = Some((slot, id));
        self.rare.get_mut(slot as usize)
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
        if let Some(rare) = self.own_rare(id) {
            rare.padding = padding;
        }
    }

    pub fn set_border(&mut self, id: FragmentId, border: PhysicalEdges) {
        if self.get(id).map(|fragment| fragment.border(self)) == Some(border) {
            return;
        }
        if let Some(rare) = self.own_rare(id) {
            rare.border = border;
        }
    }

    pub fn set_margin(&mut self, id: FragmentId, margin: PhysicalEdges) {
        if self.get(id).map(|fragment| fragment.margin(self)) == Some(margin) {
            return;
        }
        if let Some(rare) = self.own_rare(id) {
            rare.margin = margin;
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

    /// The cold record of `id`, when it has any cold data at all.
    #[inline]
    fn extras_of(&self, id: FragmentId) -> Option<&FragmentExtras> {
        self.extras.get(&id).map(|record| &**record)
    }

    /// The cold record of `id`, made when it has none yet.
    fn extras_entry(&mut self, id: FragmentId) -> &mut FragmentExtras {
        self.extras.entry(id).or_default()
    }

    /// Drop the cold record of `id` once nothing is left in it.
    fn prune_extras(&mut self, id: FragmentId) {
        if self.extras.get(&id).is_some_and(|record| record.is_empty()) {
            self.extras.remove(&id);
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

    /// Free the slot of a fragment. Another fragment gets the same id next, so every table with
    /// the id as its key must forget it here. Lookups by node are the work of the caller.
    fn free_fragment(&mut self, id: FragmentId) {
        fn forget<V>(map: &mut FxHashMap<FragmentId, V>, id: FragmentId) {
            if !map.is_empty() {
                map.remove(&id);
            }
        }
        self.drop_extras(id);
        forget(&mut self.transforms, id);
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
            }
            None => {
                self.transforms.remove(&id);
            }
        }
    }

    pub(crate) fn has_transforms(&self) -> bool {
        !self.transforms.is_empty()
    }

    pub fn transform(&self, id: FragmentId) -> Option<[f32; 6]> {
        self.transforms.get(&id).map(|transform| transform.matrix)
    }

    pub fn transform_origin_pct(&self, id: FragmentId) -> [f32; 2] {
        self.transforms
            .get(&id)
            .map_or([0.5, 0.5], |transform| transform.origin_pct)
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

    pub fn register_inline_node(&mut self, node: NodeId, fragment: FragmentId) {
        if self.node_fragments.get(SlotKind::Inline, &node) == Some(&fragment) {
            return;
        }
        let before = self.node_fragments.insert(SlotKind::Inline, node, fragment);
        self.log_inline(InlineChange::Line(node, before));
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

    fn copy_evicted_layout(&mut self, src: &FragmentTree, src_id: FragmentId, id: FragmentId) {
        if let Some(layout) = src.evicted_layouts.get(src_id) {
            self.evicted_layouts.insert(id, layout.clone());
            self.set_evicted_shift(id, src.evicted_shift(src_id).unwrap_or_default());
            if let Some(partial) = src.partial_lines(src_id) {
                self.partial_lines.insert(id, partial);
            }
            if let Some(lines) = src.evicted_lines.get(&src_id) {
                self.evicted_lines.insert(id, lines.clone());
            }
        }
    }

    /// Returns whether `columns` were not noted before. Text in columns loses its lines only in a
    /// layout, so one look at the text in them is enough for all reads until the next one.
    pub(crate) fn note_checked_columns(&mut self, columns: FragmentId) -> bool {
        !std::mem::replace(&mut self.extras_entry(columns).columns_checked, true)
    }

    pub fn register_inline_node_extra(&mut self, node: NodeId, fragment: FragmentId) {
        let Some(&first) = self.node_fragments.get(SlotKind::Inline, &node) else {
            self.register_inline_node(node, fragment);
            return;
        };
        if first == fragment {
            return;
        }
        if self.inline_extra_seen.contains(&(node, fragment)) {
            return;
        }
        self.inline_node_extra
            .entry(node)
            .or_default()
            .push(fragment);
        self.inline_extra_seen.insert((node, fragment));
        self.log_inline(InlineChange::Extra(node));
    }

    pub fn register_letter_node(&mut self, node: NodeId, fragment: FragmentId) {
        let before = self.letter_fragments.insert(node, fragment);
        self.log_inline(InlineChange::Letter(node, before));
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

    /// Take out the stand-ins of all text that got its lines since `before`. The lines place the
    /// same inline elements, so a read would find each of those twice.
    pub(crate) fn drop_stand_ins(&mut self, before: &FragmentMark) {
        self.drop_inline_boxes(before, Self::is_outdated_stand_in);
    }

    fn drop_inline_boxes(
        &mut self,
        before: &FragmentMark,
        is_outdated: impl Fn(&Self, FragmentId) -> bool,
    ) {
        for index in before.inline_log..self.inline_log.len() {
            let InlineChange::Line(node, _) = self.inline_log[index] else {
                continue;
            };
            let tree: &Self = self;
            let fragments = tree.fragments_for_node(node).iter().copied();
            let outdated: SmallVec<[FragmentId; 2]> =
                fragments.filter(|&id| is_outdated(tree, id)).collect();
            for id in outdated {
                self.unregister_node(Some(node), id);
                self.replaced.insert(id, None);
            }
        }
    }

    fn is_outdated_stand_in(&self, id: FragmentId) -> bool {
        let Some(owner) = self.stand_in_owner(id) else {
            return false;
        };
        let text = self.text_fragment(owner).and_then(|id| self.get(id));
        let payload = text.map(Fragment::payload);
        let is_evicted = matches!(payload, Some(FragmentPayload::EvictedInline { .. }));
        self.is_detached(owner) || !is_evicted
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

    /// Record a part of an inline element that blocks split. A box laid out again takes the
    /// place of its older fragment.
    pub fn register_split_part(&mut self, node: NodeId, fragment: FragmentId) {
        let before = self.put_split_part(node, fragment);
        self.log_inline(InlineChange::SplitPart(node, before));
    }

    fn put_split_part(&mut self, node: NodeId, fragment: FragmentId) -> Option<FragmentId> {
        let box_of = |id: FragmentId| self.fragments.get(id.index()).map(|part| part.box_id);
        let own_box = box_of(fragment);
        let parts = self.split_parts.get(&node).map(SmallVec::as_slice);
        let older = parts
            .unwrap_or(&[])
            .iter()
            .position(|&part| box_of(part) == own_box);
        let parts = self.split_parts.entry(node).or_default();
        let Some(index) = older else {
            parts.push(fragment);
            return None;
        };
        Some(std::mem::replace(&mut parts[index], fragment))
    }

    /// The parts of the inline element `node`, if blocks split it.
    #[inline]
    pub fn split_parts(&self, node: NodeId) -> SmallVec<[FragmentId; 4]> {
        if self.split_parts.is_empty() {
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

    /// Note a registration that a rollback may have to undo, while some mark can still reach it.
    fn log_inline(&mut self, change: InlineChange) {
        if self.open_marks == 0 {
            return;
        }
        self.inline_log.push(change);
        #[cfg(test)]
        {
            self.inline_log_peak = self.inline_log_peak.max(self.inline_log.len());
        }
    }

    pub fn mark(&mut self) -> FragmentMark {
        self.open_marks = self.open_marks.saturating_add(1);
        FragmentMark {
            alloc_order: self.alloc_order.len(),
            rare: self.rare.len(),
            lines: self.lines.len(),
            line_items: self.line_items.len(),
            glyphs: self.shaped_glyphs.len(),
            sticky: self.sticky_constraints.len(),
            grid: self.grid_infos.len(),
            columns: self.column_infos.len(),
            inline_log: self.inline_log.len(),
        }
    }

    pub(crate) fn has_sticky_since(&self, mark: FragmentMark) -> bool {
        self.sticky_constraints.len() > mark.sticky
    }

    /// Release what only a rollback needs. No mark outlives its layout, and the log has an entry
    /// for every inline element and every text of the page.
    pub(crate) fn drop_undo_log(&mut self) {
        self.inline_log = Vec::new();
        self.open_marks = 0;
    }

    /// Close one open mark. Once the last one closes, no rollback can reach the log, so it can go.
    pub fn release(&mut self) {
        self.open_marks = self.open_marks.saturating_sub(1);
        if self.open_marks > 0 {
            return;
        }
        self.inline_log.clear();
        if self.inline_log.capacity() > INLINE_LOG_KEEP {
            self.inline_log.shrink_to(INLINE_LOG_KEEP);
        }
    }

    #[cfg(test)]
    pub(crate) fn inline_log_peak(&self) -> usize {
        self.inline_log_peak
    }

    pub fn rollback(&mut self, mark: FragmentMark) {
        // Undoing each registration, and not only dropping those of freed fragments, keeps a node
        // that was laid out before the probe findable without a search through the whole tree.
        while self.inline_log.len() > mark.inline_log {
            if let Some(change) = self.inline_log.pop() {
                self.undo_inline_change(change);
            }
        }
        while self.alloc_order.len() > mark.alloc_order {
            if let Some(id) = self.alloc_order.pop() {
                if let Some(fragment) = self.fragments.get(id.index()) {
                    let node = fragment.node_id;
                    self.unregister_node(node, id);
                }
                self.free_fragment(id);
            }
        }
        // Trials are undone often, so this looks only at the records that go. An entry that stays
        // behind for one is harmless, as a match compares records.
        for rare in self.rare.drain(mark.rare.min(self.rare.len())..) {
            let hash = rare_hash(&rare);
            let entry = self.rare_index.get(&hash);
            if entry.is_some_and(|entry| entry.slot as usize >= mark.rare) {
                self.rare_index.remove(&hash);
            }
        }
        self.rare_changed = self
            .rare_changed
            .filter(|&(slot, _)| (slot as usize) < mark.rare);
        self.lines.truncate(mark.lines);
        self.line_items.truncate(mark.line_items);
        self.shaped_glyphs.truncate(mark.glyphs);
        self.sticky_constraints.truncate(mark.sticky);
        self.grid_infos.truncate(mark.grid);
        self.column_infos.truncate(mark.columns);
    }

    fn undo_inline_change(&mut self, change: InlineChange) {
        match change {
            InlineChange::Line(node, before) => match before {
                Some(fragment) => {
                    self.node_fragments.insert(SlotKind::Inline, node, fragment);
                }
                None => {
                    self.node_fragments.remove(SlotKind::Inline, &node);
                }
            },
            InlineChange::Letter(node, before) => {
                restore_entry(&mut self.letter_fragments, node, before);
            }
            InlineChange::Extra(node) => {
                if let Some(id) = remove_last(&mut self.inline_node_extra, node) {
                    self.inline_extra_seen.remove(&(node, id));
                }
            }
            InlineChange::SplitPart(node, None) => {
                remove_last(&mut self.split_parts, node);
            }
            InlineChange::SplitPart(node, Some(before)) => {
                self.put_split_part(node, before);
            }
        }
    }

    pub fn copy_subtree_from(
        &mut self,
        src: &FragmentTree,
        src_id: FragmentId,
    ) -> Option<(FragmentId, Vec<(FragmentId, FragmentId)>)> {
        let mut mapping = Vec::new();
        let root = self.copy_node_from(src, src_id, &mut mapping)?;
        self.copy_inline_extra_mappings(src, &mapping);
        for (old, new) in &mapping {
            if let Some(&gap) = src.inline_bottom_gaps.get(*old) {
                self.inline_bottom_gaps.insert(*new, gap);
            }
            let Some(record) = src.extras_of(*old) else {
                continue;
            };
            if let Some(extents) = record.ruby_extents {
                self.extras_entry(*new).ruby_extents = Some(extents);
            }
        }
        self.copy_left_behind(src, &mapping);
        Some((root, mapping))
    }

    /// Copy what each of the boxes left to those around it, so that the next layout can reuse any
    /// of them. A list that lost a fragment has no copy, and its box is laid out again.
    fn copy_left_behind(&mut self, src: &FragmentTree, mapping: &[(FragmentId, FragmentId)]) {
        if src.pending_oofs.is_empty() && src.left_floats.is_empty() {
            return;
        }
        let mut copies = FxHashMap::default();
        for &(old, new) in mapping {
            if let Some(floats) = src.left_floats.get(&old) {
                self.left_floats.insert(new, floats.clone());
            }
            let Some(pending) = src.pending_oofs.get(&old) else {
                continue;
            };
            if copies.is_empty() {
                copies.extend(mapping.iter().copied());
            }
            if let Some(pending) = copy_pending(pending, &copies) {
                self.pending_oofs.insert(new, pending);
            }
        }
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

    /// Find what the copy of a fragment needs. Only the tree of the last pass is copied from, so
    /// one call per pass is enough and no layout has to keep the indexes up to date.
    pub(crate) fn index_for_copies(&mut self) {
        self.index_evicted_text();
        self.index_slices();
    }

    /// Columns can cut every text of a page, and a box must not look at all of those to be copied.
    /// The place of a slice in its text goes with it, as the copies have to be in the same order.
    fn index_slices(&mut self) {
        let mut slices = std::mem::take(&mut self.slices);
        slices.clear();
        for (&node, ids) in &self.inline_node_extra {
            for (place, &id) in ids.iter().enumerate() {
                if let Some(id) = self.current(id) {
                    slices.entry(id).or_default().push((place, node));
                }
            }
        }
        self.slices = slices;
    }

    fn index_evicted_text(&mut self) {
        let mut index: FxHashMap<FragmentId, EvictedText> = FxHashMap::default();
        // Until its text has lines, everything in a sticky box is linked to the box itself, and not
        // to the child that says the text is evicted.
        let evicted = |id: FragmentId| {
            let payload = self.get(self.text_fragment(id)?)?.payload();
            matches!(payload, FragmentPayload::EvictedInline { .. }).then_some(id)
        };
        let mut last_children: FxHashMap<FragmentId, Option<FragmentId>> = FxHashMap::default();
        for &id in &self.alloc_order {
            #[cfg(test)]
            crate::fragment_visits::visit();
            let Some(fragment) = self.get(id) else {
                continue;
            };
            let Some(text) = fragment.parent.and_then(evicted) else {
                continue;
            };
            if fragment.next_sibling.is_some() {
                continue;
            }
            let last_child = *last_children
                .entry(text)
                .or_insert_with(|| self.last_child_of(text).flatten());
            if last_child != Some(id) {
                index.entry(text).or_default().pieces.push(id);
            }
        }
        let nodes = self.node_fragments.iter(SlotKind::Inline);
        let parts = self.split_parts.iter();
        let parts = parts.flat_map(|(&node, parts)| parts.iter().map(move |&id| (node, id)));
        for (node, id) in nodes.chain(parts) {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if let Some(text) = self.current(id).and_then(evicted) {
                index.entry(text).or_default().nodes.push(node);
            }
        }
        self.evicted_text = index;
    }

    fn copy_evicted_text(&mut self, src: &FragmentTree, src_id: FragmentId, new_id: FragmentId) {
        let Some(text) = src.evicted_text.get(&src_id) else {
            return;
        };
        for piece in text.pieces.iter().filter_map(|&id| src.get(id)) {
            self.push_fragment(Fragment {
                parent: Some(new_id),
                ..*piece
            });
        }
        for &node in &text.nodes {
            self.register_inline_node(node, new_id);
            if src.split_parts(node).contains(&src_id) {
                self.register_split_part(node, new_id);
            }
        }
    }

    /// Give the fragments the ids that their boxes have in a new box tree. A box without one keeps
    /// the old id, which nothing reads: no cached layout is left of it or of a box around it.
    pub(crate) fn renumber_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        for index in 0..self.fragments.len() as u32 {
            if let Some(fragment) = self.fragments.get_mut(index) {
                fragment.box_id = new_id(fragment.box_id).unwrap_or(fragment.box_id);
            }
        }
        for item in &mut self.line_items {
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

    fn copy_inline_extra_mappings(
        &mut self,
        src: &FragmentTree,
        mapping: &[(FragmentId, FragmentId)],
    ) {
        if src.slices.is_empty() {
            return;
        }
        let mut copies = Vec::new();
        for (old, new) in mapping {
            #[cfg(test)]
            crate::lookup_steps::record();
            let slices = src.slices.get(old).into_iter().flatten();
            copies.extend(slices.map(|&(place, node)| (place, node, *new)));
        }
        sort_keyed(&mut copies, &mut |&(place, ..)| (place, 0));
        for (_, node, new) in copies {
            self.register_inline_node_extra(node, new);
        }
    }

    fn copy_node_from(
        &mut self,
        src: &FragmentTree,
        src_id: FragmentId,
        mapping: &mut Vec<(FragmentId, FragmentId)>,
    ) -> Option<FragmentId> {
        #[cfg(test)]
        crate::fragment_visits::copy();
        let source = *src.get(src_id)?;
        let rare = if source.rare_idx == NO_RARE {
            None
        } else {
            src.rare.get(source.rare_idx as usize).copied()
        };
        let payload = source.payload();
        let mut fragment = source;
        fragment.parent = None;
        fragment.next_sibling = None;
        fragment.first_child = None;
        fragment.rare_idx = NO_RARE;
        fragment.set_flag(FLAG_OWNS_RARE, false);
        fragment.set_payload(FragmentPayload::None);
        let new_id = self.push_fragment(fragment);
        if let Some(record) = src.freed_blocks.get(&src_id) {
            self.freed_blocks.insert(new_id, record.clone());
            self.freed_dirty = true;
        }
        if let Some(transform) = src.transforms.get(&src_id).copied() {
            self.transforms.insert(new_id, transform);
        }
        if let Some(&margins) = src.collapsed_margins.get(src_id) {
            self.collapsed_margins.insert(new_id, margins);
        }
        if let Some(record) = src.extras_of(src_id) {
            let copy = FragmentExtras {
                perspective: record.perspective,
                field_text: record.field_text.clone(),
                anchor_link: record
                    .anchor_link
                    .and_then(|(anchor, axes)| Some((map_fragment(mapping, anchor)?, axes))),
                ..FragmentExtras::default()
            };
            self.has_perspective |= copy.perspective.is_some();
            if !copy.is_empty() {
                *self.extras_entry(new_id) = copy;
            }
        }
        let split_node = src.split_block_node(src_id);
        mapping.push((src_id, new_id));
        if let Some(rare) = rare {
            self.put_rare(new_id, rare);
        }
        let mut child = source.first_child;
        let mut last = None;
        while let Some(child_id) = child {
            let next = src.get(child_id).and_then(|f| f.next_sibling);
            if let Some(new_child) = self.copy_node_from(src, child_id, mapping) {
                last = self.append_child_after(new_id, last, new_child);
            }
            child = next;
        }
        self.copy_payload(src, src_id, new_id, payload, mapping);
        if let Some(node) = split_node {
            self.register_split_block(node, new_id);
        }
        Some(new_id)
    }

    fn copy_payload(
        &mut self,
        src: &FragmentTree,
        src_id: FragmentId,
        new_id: FragmentId,
        payload: FragmentPayload,
        mapping: &[(FragmentId, FragmentId)],
    ) {
        match payload {
            FragmentPayload::None => {}
            FragmentPayload::EvictedInline { line_count } => {
                self.has_evicted = true;
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::EvictedInline { line_count });
                }
                self.copy_evicted_text(src, src_id, new_id);
                self.copy_evicted_layout(src, src_id, new_id);
            }
            FragmentPayload::Sticky(index) => {
                let Some(mut constraint) = src.sticky(index).copied() else {
                    return;
                };
                constraint.containing_block_fragment = constraint
                    .containing_block_fragment
                    .and_then(|id| map_fragment(mapping, id));
                constraint.scroll_container_fragment = constraint
                    .scroll_container_fragment
                    .and_then(|id| map_fragment(mapping, id));
                let new_index = self.push_sticky(constraint);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::Sticky(new_index));
                }
                self.copy_evicted_text(src, src_id, new_id);
                self.copy_evicted_layout(src, src_id, new_id);
            }
            FragmentPayload::Grid(index) => {
                let Some(info) = src.grid_info(index).cloned() else {
                    return;
                };
                let new_index = self.push_grid_info(info);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::Grid(new_index));
                }
            }
            FragmentPayload::Columns(index) => {
                let Some(info) = src.column_info(index).copied() else {
                    return;
                };
                let new_index = self.push_column_info(info);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::Columns(new_index));
                }
                self.copy_evicted_layout(src, src_id, new_id);
            }
            FragmentPayload::LineRange { start, len } => {
                // Atomic boxes are children of the fragment that owns their line. Pairing the
                // child lists avoids searching the whole copied subtree for each of them.
                let atoms: FxHashMap<FragmentId, FragmentId> =
                    src.children(src_id).zip(self.children(new_id)).collect();
                let start = start as usize;
                let lines = src
                    .lines
                    .get(start..start.saturating_add(len as usize))
                    .unwrap_or(&[]);
                let mut new_lines: SmallVec<[LineBox; 4]> = SmallVec::with_capacity(lines.len());
                let mut nodes: SmallVec<[NodeId; 4]> = SmallVec::new();
                for line in lines {
                    let mut copied = *line;
                    let item_start = line.item_start as usize;
                    let items = src
                        .line_items
                        .get(item_start..item_start.saturating_add(line.item_len as usize))
                        .unwrap_or(&[]);
                    let mut new_items: SmallVec<[LineItem; 4]> =
                        SmallVec::with_capacity(items.len());
                    for item in items {
                        let copy = self.remap_line_item(src, item, &atoms, mapping, &mut nodes);
                        new_items.push(copy);
                    }
                    let (item_start, item_len) = self.push_line_items(&new_items);
                    copied.item_start = item_start;
                    copied.item_len = item_len;
                    new_lines.push(copied);
                }
                let (new_start, new_len) = self.push_lines(new_lines);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::LineRange {
                        start: new_start,
                        len: new_len,
                    });
                }
                // Only a floated letter shows DOM text in a float without a node of its own. It
                // must not replace the fragment that holds the rest of that text.
                let is_floated_letter = src
                    .get(src_id)
                    .is_some_and(|f| f.is_float() && f.node_id.is_none());
                for node in nodes {
                    let is_extra = src
                        .inline_node_extra
                        .get(&node)
                        .is_some_and(|list| list.iter().any(|&id| src.current(id) == Some(src_id)));
                    let is_split_part = src.split_parts(node).contains(&src_id);
                    if is_floated_letter {
                        self.register_letter_node(node, new_id);
                    } else if is_extra {
                        self.register_inline_node_extra(node, new_id);
                    } else {
                        self.register_inline_node(node, new_id);
                    }
                    if is_split_part {
                        self.register_split_part(node, new_id);
                    }
                }
            }
        }
    }

    fn remap_line_item(
        &mut self,
        src: &FragmentTree,
        item: &LineItem,
        atoms: &FxHashMap<FragmentId, FragmentId>,
        mapping: &[(FragmentId, FragmentId)],
        nodes: &mut SmallVec<[NodeId; 4]>,
    ) -> LineItem {
        let mut item = item.clone();
        match &mut item {
            LineItem::TextRun {
                node_id,
                glyph_start,
                glyph_len,
                ..
            } => {
                if let Some(node) = *node_id {
                    nodes.push(node);
                }
                let gs = *glyph_start as usize;
                let glyphs = src
                    .shaped_glyphs
                    .get(gs..gs.saturating_add(*glyph_len as usize))
                    .unwrap_or(&[]);
                let (new_start, new_len) = self.push_glyphs(glyphs);
                *glyph_start = new_start;
                *glyph_len = new_len;
            }
            LineItem::InlineBoxDecoration { node_id, .. } => {
                if let Some(node) = *node_id {
                    nodes.push(node);
                }
            }
            LineItem::AtomicBox { fragment_id, .. } => {
                if let Some(node) = src.get(*fragment_id).and_then(|f| f.node_id) {
                    nodes.push(node);
                }
                let mapped = atoms.get(fragment_id).copied();
                if let Some(mapped) = mapped.or_else(|| map_fragment(mapping, *fragment_id)) {
                    *fragment_id = mapped;
                }
            }
        }
        item
    }

    pub fn shift_lines_and_items(
        &mut self,
        frag_id: FragmentId,
        delta: f32,
        mode: crate::geometry::WritingMode,
    ) {
        if delta.abs() < 1e-6 {
            return;
        }
        let (dx, dy) =
            match mode {
                crate::geometry::WritingMode::HorizontalTb => (0.0, delta),
                crate::geometry::WritingMode::VerticalRl
                | crate::geometry::WritingMode::SidewaysRl => (-delta, 0.0),
                crate::geometry::WritingMode::VerticalLr
                | crate::geometry::WritingMode::SidewaysLr => (delta, 0.0),
            };
        let Some(fragment) = self.get_mut(frag_id) else {
            return;
        };
        fragment.set_flag(FLAG_CONTENT_MOVED, true);
        if self.evicted_layouts.contains_key(frag_id) {
            let (x, y) = self.evicted_shift(frag_id).unwrap_or_default();
            self.set_evicted_shift(frag_id, (x + dx, y + dy));
        }
        self.shift_content(frag_id, (dx, dy));
    }

    /// Move the lines and the children of `id` within it. The text child of a sticky box is as
    /// large as the box, so only the lines in it move.
    pub(crate) fn shift_content(&mut self, id: FragmentId, (dx, dy): (f32, f32)) {
        let text = self.text_fragment(id);
        let payload = text.and_then(|text| self.get(text)).map(Fragment::payload);
        if let Some(FragmentPayload::LineRange { start, len }) = payload {
            let start = start as usize;
            let end = start.saturating_add(len as usize).min(self.lines.len());
            for line_index in start..end {
                if let Some(line) = self.lines.get_mut(line_index) {
                    line.rect.x += dx;
                    line.rect.y += dy;
                    let item_start = line.item_start as usize;
                    let item_end = item_start
                        .saturating_add(line.item_len as usize)
                        .min(self.line_items.len());
                    let items = self.line_items.get_mut(item_start..item_end);
                    for item in items.into_iter().flatten() {
                        shift_line_item(item, dx, dy);
                    }
                }
            }
        }
        let mut child = self.get(id).and_then(|f| f.first_child);
        while let Some(child_id) = child {
            let next = self.get(child_id).and_then(|f| f.next_sibling);
            let moved = self.get_mut(child_id).filter(|_| text != Some(child_id));
            if let Some(child_frag) = moved {
                child_frag.border_rect.x += dx;
                child_frag.border_rect.y += dy;
            }
            child = next;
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
            // A sticky box has its constraint here and not its text. The old one is right, since
            // the container of the new one was not there to resolve it against.
            if !matches!(old.payload(), FragmentPayload::Sticky(_)) {
                slot.set_payload(new.payload());
            }
        }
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
            child = next;
        }
        self.unregister_node(new.node_id, new_id);
        self.transforms.remove(&new_id);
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
    }
    #[inline]
    pub fn get(&self, id: FragmentId) -> Option<&Fragment> {
        self.fragments.get(id.index())
    }
    #[inline]
    pub fn get_mut(&mut self, id: FragmentId) -> Option<&mut Fragment> {
        self.fragments.get_mut(id.index())
    }
    pub fn push_line_items(&mut self, items: &[LineItem]) -> (u32, u32) {
        let start_index = self.line_items.len();
        let start = u32_len(start_index);
        grow_text(&mut self.line_items, items.len());
        self.line_items.extend_from_slice(items);
        (start, u32_len(self.line_items.len() - start_index))
    }
    pub fn line_items(&self, line: &LineBox) -> &[LineItem] {
        let start = line.item_start as usize;
        let Some(end) = start.checked_add(line.item_len as usize) else {
            return &[];
        };
        self.line_items.get(start..end).unwrap_or(&[])
    }
    /// Copy the items of `line` to the item table, moved by `(dx, dy)`.
    pub fn copy_line_items_shifted(&mut self, line: &LineBox, dx: f32, dy: f32) -> (u32, u32) {
        let src_start = line.item_start as usize;
        let src_len = line.item_len as usize;
        let start = self.line_items.len();
        if src_start
            .checked_add(src_len)
            .is_some_and(|end| end <= self.line_items.len())
        {
            grow_text(&mut self.line_items, src_len);
            self.line_items
                .extend_from_within(src_start..src_start + src_len);
            for item in &mut self.line_items[start..] {
                shift_line_item(item, dx, dy);
            }
        }
        (u32_len(start), u32_len(self.line_items.len() - start))
    }
    /// Move the lines of a range and their items in place by `(dx, dy)`.
    pub fn shift_line_range(&mut self, start: u32, len: u32, dx: f32, dy: f32) {
        let start = start as usize;
        let Some(end) = start.checked_add(len as usize) else {
            return;
        };
        let Some(lines) = self.lines.get_mut(start..end) else {
            return;
        };
        let items = &mut self.line_items;
        for line in lines {
            line.rect.x += dx;
            line.rect.y += dy;
            let item_start = line.item_start as usize;
            let Some(item_end) = item_start.checked_add(line.item_len as usize) else {
                continue;
            };
            let Some(items) = items.get_mut(item_start..item_end) else {
                continue;
            };
            for item in items {
                shift_line_item(item, dx, dy);
            }
        }
    }
    /// Record the extra inline fragments of the lines in a range for `fragment`.
    pub fn register_inline_extras_in_lines(&mut self, start: u32, len: u32, fragment: FragmentId) {
        let start = start as usize;
        let Some(end) = start.checked_add(len as usize) else {
            return;
        };
        for index in start..end {
            let Some(line) = self.lines.get(index).copied() else {
                continue;
            };
            let item_start = line.item_start as usize;
            let Some(item_end) = item_start.checked_add(line.item_len as usize) else {
                continue;
            };
            for item_index in item_start..item_end {
                let node = match self.line_items.get(item_index) {
                    Some(LineItem::TextRun {
                        node_id: Some(node),
                        ..
                    })
                    | Some(LineItem::InlineBoxDecoration {
                        node_id: Some(node),
                        ..
                    }) => *node,
                    _ => continue,
                };
                self.register_inline_node_extra(node, fragment);
            }
        }
    }
    pub fn push_lines(&mut self, lines: impl IntoIterator<Item = LineBox>) -> (u32, u32) {
        let start_index = self.lines.len();
        let start = u32_len(start_index);
        let mut lines = lines.into_iter();
        grow_text(&mut self.lines, lines.size_hint().0);
        self.lines.extend(&mut lines);
        (start, u32_len(self.lines.len() - start_index))
    }
    pub fn lines_for(&self, frag: &Fragment) -> &[LineBox] {
        match frag.payload() {
            FragmentPayload::LineRange { start, len } => {
                let start = start as usize;
                let Some(end) = start.checked_add(len as usize) else {
                    return &[];
                };
                self.lines.get(start..end).unwrap_or(&[])
            }
            _ => &[],
        }
    }
    pub fn push_glyphs(&mut self, glyphs: &[FragmentGlyph]) -> (u32, u32) {
        let start_index = self.shaped_glyphs.len();
        let start = u32_len(start_index);
        grow_text(&mut self.shaped_glyphs, glyphs.len());
        self.shaped_glyphs.extend_from_slice(glyphs);
        (start, u32_len(self.shaped_glyphs.len() - start_index))
    }
    pub fn push_shaped_glyphs(&mut self, glyphs: &[ShapedGlyph], is_vertical: bool) -> (u32, u32) {
        let start_index = self.shaped_glyphs.len();
        let start = u32_len(start_index);
        grow_text(&mut self.shaped_glyphs, glyphs.len());
        self.shaped_glyphs
            .extend(glyphs.iter().map(|glyph| FragmentGlyph {
                glyph_id: glyph.glyph_id,
                cluster: glyph.cluster,
                advance: if is_vertical {
                    glyph.y_advance
                } else {
                    glyph.x_advance
                },
                x_offset: glyph.x_offset,
                y_offset: glyph.y_offset,
            }));
        (start, u32_len(self.shaped_glyphs.len() - start_index))
    }
    pub fn glyphs(&self) -> &[FragmentGlyph] {
        &self.shaped_glyphs
    }
    pub fn shift_glyph_clusters(&mut self, start: u32, len: u32, offset: u32) {
        let start = start as usize;
        let end = start.saturating_add(len as usize);
        for glyph in self.shaped_glyphs.get_mut(start..end).unwrap_or_default() {
            glyph.cluster = glyph.cluster.saturating_add(offset);
        }
    }
    pub fn push_sticky(&mut self, s: StickyConstraint) -> u32 {
        let Ok(index) = u32::try_from(self.sticky_constraints.len()) else {
            return u32::MAX;
        };
        self.sticky_constraints.push(s);
        index
    }
    pub fn sticky(&self, idx: u32) -> Option<&StickyConstraint> {
        self.sticky_constraints.get(idx as usize)
    }
    pub(crate) fn set_sticky(&mut self, idx: u32, constraint: StickyConstraint) {
        if let Some(slot) = self.sticky_constraints.get_mut(idx as usize) {
            *slot = constraint;
        }
    }
    pub fn push_grid_info(&mut self, info: DetailedGridInfo) -> u32 {
        let Ok(index) = u32::try_from(self.grid_infos.len()) else {
            return u32::MAX;
        };
        self.grid_infos.push(info);
        index
    }
    pub fn grid_info(&self, idx: u32) -> Option<&DetailedGridInfo> {
        self.grid_infos.get(idx as usize)
    }
    pub fn push_column_info(&mut self, info: ColumnInfo) -> u32 {
        let Ok(index) = u32::try_from(self.column_infos.len()) else {
            return u32::MAX;
        };
        self.column_infos.push(info);
        index
    }
    pub fn column_info(&self, idx: u32) -> Option<&ColumnInfo> {
        self.column_infos.get(idx as usize)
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
        if !self.node_extra_fragments.is_empty() {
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
fn u32_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

pub(crate) fn shift_line_item(item: &mut LineItem, dx: f32, dy: f32) {
    match item {
        LineItem::TextRun { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
        LineItem::InlineBoxDecoration { rect, .. } => {
            rect.x += dx;
            rect.y += dy;
        }
        LineItem::AtomicBox { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
    }
}

fn map_fragment(mapping: &[(FragmentId, FragmentId)], id: FragmentId) -> Option<FragmentId> {
    mapping
        .iter()
        .find(|(old, _)| *old == id)
        .map(|(_, new)| *new)
}

#[derive(Clone, Copy, Debug)]
pub struct FragmentMark {
    alloc_order: usize,
    rare: usize,
    lines: usize,
    line_items: usize,
    glyphs: usize,
    sticky: usize,
    grid: usize,
    columns: usize,
    inline_log: usize,
}

#[cfg(test)]
mod tests {
    use super::{
        DetailedGridInfo, Fragment, FragmentGlyph, FragmentInit, FragmentPayload, FragmentTree,
        LayoutCache, LineBox, LineItem, SlotKind, StickyConstraint,
    };
    use crate::geometry::{PhysicalEdges, PhysicalRect};
    use crate::{BoxId, FragmentId};
    use wave_dom::NodeId;
    use wave_text::shape::ShapedGlyph;
    use std::collections::{HashMap, HashSet};
    use std::mem::size_of;

    #[test]
    fn storage_lengths_saturate_without_panicking() {
        assert_eq!(super::u32_len(5), 5);
        assert_eq!(super::u32_len(usize::MAX), u32::MAX);
    }

    fn box_id(index: u32) -> BoxId {
        BoxId::from_index(index).expect("box id")
    }
    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }
    fn edges(top: f32, right: f32, bottom: f32, left: f32) -> PhysicalEdges {
        PhysicalEdges {
            top,
            right,
            bottom,
            left,
        }
    }
    fn empty_fragment(box_index: u32, node_index: Option<u32>) -> FragmentInit {
        FragmentInit::new(
            box_id(box_index),
            node_index.and_then(NodeId::from_index),
            PhysicalRect::default(),
        )
    }
    #[test]
    fn size_budgets_hold() {
        assert_eq!(size_of::<Option<BoxId>>(), 4);
        assert_eq!(size_of::<Option<FragmentId>>(), 4);
        assert_eq!(size_of::<Option<NodeId>>(), 4);
        assert_eq!(size_of::<Fragment>(), 60);
        assert_eq!(size_of::<LineBox>(), 40);
        assert_eq!(size_of::<FragmentGlyph>(), 20);
        assert_eq!(size_of::<FragmentPayload>(), 12);
    }
    fn fragment_id(index: u32) -> FragmentId {
        FragmentId::from_index(index).expect("fragment id")
    }

    #[test]
    fn chunked_map_finds_overwrites_and_removes_out_of_order() {
        let mut map = super::ChunkedMap::default();
        let ids = [5u32, 2, 300, 255, 256, 257];
        let values = [10u32, 20, 30, 40, 50, 60];
        for (&index, &value) in ids.iter().zip(values.iter()) {
            map.insert(fragment_id(index), value);
        }
        for (&index, &value) in ids.iter().zip(values.iter()) {
            assert_eq!(map.get(fragment_id(index)), Some(&value));
        }
        map.insert(fragment_id(2), 99);
        assert_eq!(map.get(fragment_id(2)), Some(&99));
        assert_eq!(map.iter().count(), ids.len());
        // Removing the middle of a chunk moves the last entry of that chunk into its place.
        assert_eq!(map.remove(fragment_id(5)), Some(10));
        assert_eq!(map.get(fragment_id(5)), None);
        assert_eq!(map.get(fragment_id(255)), Some(&40));
        assert_eq!(map.get(fragment_id(2)), Some(&99));
        // Renaming an entry moves its value to another id.
        let value = map.remove(fragment_id(300)).expect("the value");
        map.insert(fragment_id(400), value);
        assert_eq!(map.get(fragment_id(300)), None);
        assert_eq!(map.get(fragment_id(400)), Some(&30));
        // A chunk that loses its last entry gives its memory back.
        assert!(map.chunks[1].is_some());
        for index in [400, 256, 257] {
            assert!(map.remove(fragment_id(index)).is_some());
        }
        assert!(map.chunks[1].is_none());
        assert_eq!(map.iter().count(), 2);
    }

    #[test]
    fn chunked_map_retains_entries_and_frees_empty_chunks() {
        let mut map: super::ChunkedMap<u32> = super::ChunkedMap::default();
        for index in [1u32, 2, 255, 256, 300] {
            map.insert(fragment_id(index), index);
        }
        map.retain(|id, value| {
            *value += 1;
            id.index() != 2 && id.index() != 256 && id.index() != 300
        });
        let entries: Vec<_> = map.iter().map(|(id, &value)| (id.index(), value)).collect();
        assert_eq!(entries, vec![(1, 2), (255, 256)]);
        assert!(map.chunks[1].is_none());
    }

    #[test]
    fn chunked_map_counts_defaults_edits_and_retains_entries() {
        let mut map: super::ChunkedMap<u32> = super::ChunkedMap::default();
        assert_eq!(map.len(), 0);
        for index in [1u32, 300, 600] {
            map.insert(fragment_id(index), index);
        }
        assert_eq!(map.len(), 3);
        assert_eq!(map.chunk_count(), 3);
        let entry = map.get_or_default(fragment_id(301));
        assert_eq!(*entry, 0);
        *entry = 7;
        assert_eq!(map.len(), 4);
        assert_eq!(map.get(fragment_id(301)), Some(&7));
        for (_, value) in map.iter_mut() {
            *value += 1;
        }
        let entries: Vec<_> = map.iter().map(|(id, &value)| (id.index(), value)).collect();
        assert_eq!(entries, vec![(1, 2), (300, 301), (301, 8), (600, 601)]);
        map.retain(|_, value| *value < 100);
        assert_eq!(map.len(), 2);
        assert_eq!(map.chunk_count(), 2);
        assert_eq!(map.remove(fragment_id(1)), Some(2));
        assert_eq!(map.len(), 1);
        assert_eq!(map.chunk_count(), 1);
        assert!(map
            .iter_mut()
            .all(|(id, &mut value)| id.index() == 301 && value == 8));
    }

    #[test]
    fn parent_child_links_and_node_index() {
        let mut tree = FragmentTree::new();
        let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let node = NodeId::from_index(5).expect("node id");
        let first = tree.alloc_fragment(empty_fragment(1, Some(5)));
        let second = tree.alloc_fragment(empty_fragment(2, Some(5)));
        tree.append_child(root, first);
        tree.append_child(root, second);
        tree.set_root(root);
        assert_eq!(tree.root(), Some(root));
        assert_eq!(tree.len(), 3);
        let root_fragment = tree.get(root).expect("root fragment");
        assert_eq!(root_fragment.first_child, Some(first));
        assert_eq!(tree.get(first).and_then(|f| f.parent), Some(root));
        assert_eq!(tree.get(second).and_then(|f| f.parent), Some(root));
        assert_eq!(tree.get(first).and_then(|f| f.next_sibling), Some(second));
        assert_eq!(tree.get(second).and_then(|f| f.next_sibling), None);
        assert_eq!(tree.children(root).collect::<Vec<_>>(), vec![first, second]);
        assert_eq!(tree.fragments_for_node(node), &[first, second]);
        let root_node = NodeId::from_index(0).expect("node id");
        assert_eq!(tree.fragments_for_node(root_node), &[root]);
        let missing = NodeId::from_index(99).expect("node id");
        assert!(tree.fragments_for_node(missing).is_empty());
    }
    #[test]
    fn dense_node_fragments_keep_generation_and_order() {
        let node = |index, generation| NodeId::from_parts(index, generation).expect("node id");
        let frag = |index| FragmentId::from_index(index).expect("fragment id");
        let mut table = super::DenseNodeFragments::default();
        let first = node(3, 1);
        assert_eq!(table.insert(SlotKind::First, first, frag(0)), None);
        assert_eq!(table.get(SlotKind::First, &first), Some(&frag(0)));
        let second = node(3, 2);
        assert_eq!(table.insert(SlotKind::First, second, frag(1)), None);
        assert_eq!(table.len(), 1);
        assert_eq!(table.get(SlotKind::First, &second), Some(&frag(1)));
        assert_eq!(table.get(SlotKind::First, &first), None);
        assert_eq!(table.remove(SlotKind::First, &first), None);
        assert_eq!(table.get(SlotKind::First, &second), Some(&frag(1)));
        let far_index = 5 * super::NODE_CHUNK_LEN as u32 + 7;
        let far = node(far_index, 3);
        assert_eq!(table.insert(SlotKind::First, far, frag(2)), None);
        assert!(table.chunks[1..5].iter().all(|chunk| chunk.is_none()));
        let tail = node(7 * super::NODE_CHUNK_LEN as u32 + 1, 1);
        assert_eq!(table.insert(SlotKind::First, tail, frag(3)), None);
        let order: Vec<_> = table.iter(SlotKind::First).collect();
        assert_eq!(
            order,
            vec![(second, frag(1)), (far, frag(2)), (tail, frag(3))]
        );
        table.retain(SlotKind::First, |id| *id == frag(2));
        assert_eq!(table.len(), 1);
        assert!(table.chunks[0].is_none());
        assert!(table.chunks[7].is_none());
        assert_eq!(table.get(SlotKind::First, &second), None);
        assert_eq!(table.get(SlotKind::First, &far), Some(&frag(2)));
        table.shrink_to_fit();
        assert_eq!(table.chunks.len(), 6);
    }
    #[test]
    fn fragment_rects_apply_edges() {
        let mut tree = FragmentTree::new();
        let id = tree.alloc_fragment(
            FragmentInit::new(box_id(0), None, rect(10.0, 20.0, 100.0, 60.0))
                .border(edges(2.0, 4.0, 6.0, 8.0))
                .padding(edges(1.0, 3.0, 5.0, 7.0))
                .margin(edges(10.0, 20.0, 30.0, 40.0)),
        );
        let fragment = tree.get(id).expect("fragment");
        assert_eq!(fragment.padding_rect(&tree), rect(18.0, 22.0, 88.0, 52.0));
        assert_eq!(fragment.content_rect(&tree), rect(25.0, 23.0, 78.0, 46.0));
        assert_eq!(fragment.margin_rect(&tree), rect(-30.0, 10.0, 160.0, 100.0));
    }
    #[test]
    fn line_boxes_glyphs_and_side_tables_store_ranges() {
        let mut tree = FragmentTree::new();
        let glyph = FragmentGlyph {
            glyph_id: 4,
            ..Default::default()
        };
        assert_eq!(tree.push_glyphs(&[glyph, glyph]), (0, 2));
        assert_eq!(tree.glyphs(), &[glyph, glyph]);
        let shaped = ShapedGlyph {
            glyph_id: 7,
            cluster: 2,
            x_advance: 3.0,
            y_advance: 4.0,
            x_offset: 0.5,
            y_offset: 0.25,
            flags: 1,
        };
        assert_eq!(tree.push_shaped_glyphs(&[shaped], true), (2, 1));
        assert_eq!(
            tree.glyphs()[2],
            FragmentGlyph {
                glyph_id: 7,
                cluster: 2,
                advance: 4.0,
                x_offset: 0.5,
                y_offset: 0.25,
            }
        );
        let lines = vec![
            LineBox::default(),
            LineBox {
                truncated_by_line_clamp: true,
                ..Default::default()
            },
        ];
        let (start, len) = tree.push_lines(lines.clone());
        assert_eq!((start, len), (0, 2));
        let mut fragment = Fragment::new(box_id(0), None, PhysicalRect::default());
        fragment.set_payload(FragmentPayload::LineRange { start, len });
        assert_eq!(tree.lines_for(&fragment), lines.as_slice());
        fragment.set_payload(FragmentPayload::None);
        assert!(tree.lines_for(&fragment).is_empty());
        let sticky_idx = tree.push_sticky(StickyConstraint::default());
        assert!(tree.sticky(sticky_idx).is_some());
        let grid_idx = tree.push_grid_info(DetailedGridInfo::default());
        assert!(tree.grid_info(grid_idx).is_some());
    }
    #[test]
    fn fragment_rare_and_flags_fit_budgets() {
        assert!(size_of::<super::FragmentRare>() <= 80);
        let init = FragmentInit::new(box_id(0), None, rect(0.0, 0.0, 10.0, 10.0))
            .fixed_position(true)
            .inline_level(true);
        let mut tree = FragmentTree::new();
        let id = tree.alloc_fragment(init);
        let fragment = tree.get(id).expect("fragment");
        assert!(fragment.is_fixed_position());
        assert!(fragment.is_inline_level());
        assert_eq!(super::SubtreeFlags::CONTAINS_STICKY, 1 << 9);
    }
    #[test]
    fn transforms_live_in_sparse_map_and_copy() {
        let mut tree = FragmentTree::new();
        let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let child = tree.alloc_fragment(empty_fragment(1, Some(1)));
        tree.append_child(root, child);
        let matrix = [1.0, 0.0, 0.0, 1.0, 12.0, 34.0];
        assert!(!tree.has_transforms());
        tree.set_transform(child, Some(matrix), [0.25, 0.75]);
        assert!(tree.has_transforms());
        assert_eq!(tree.transform(child), Some(matrix));
        assert_eq!(tree.transform_origin_pct(child), [0.25, 0.75]);
        assert_eq!(tree.transform(root), None);
        assert_eq!(tree.transform_origin_pct(root), [0.5, 0.5]);
        let mut copy = FragmentTree::new();
        let (new_root, mapping) = copy.copy_subtree_from(&tree, root).expect("copy");
        let new_child = mapping
            .iter()
            .find(|(old, _)| *old == child)
            .map(|(_, new)| *new)
            .expect("child mapping");
        assert_eq!(copy.transform(new_root), None);
        assert_eq!(copy.transform(new_child), Some(matrix));
        assert_eq!(copy.transform_origin_pct(new_child), [0.25, 0.75]);
        assert!(copy.has_transforms());
        copy.set_transform(new_child, None, [0.5, 0.5]);
        assert!(!copy.has_transforms());
    }
    #[test]
    fn copied_lines_point_at_the_copied_atomic_boxes() {
        let atom = |fragment_id| LineItem::AtomicBox {
            fragment_id,
            x: 0.0,
            y: 0.0,
        };
        let mut tree = FragmentTree::new();
        let root = tree.alloc_fragment(empty_fragment(0, None));
        let first = tree.alloc_fragment(empty_fragment(1, None));
        let second = tree.alloc_fragment(empty_fragment(2, None));
        tree.set_children(root, &[first, second]);
        let (item_start, item_len) = tree.push_line_items(&[atom(second), atom(first)]);
        let (start, len) = tree.push_lines([LineBox {
            item_start,
            item_len,
            ..Default::default()
        }]);
        let fragment = tree.get_mut(root).expect("root");
        fragment.set_payload(FragmentPayload::LineRange { start, len });
        let mut copy = FragmentTree::new();
        copy.alloc_fragment(empty_fragment(9, None));
        let (new_root, _) = copy.copy_subtree_from(&tree, root).expect("copy");
        let children: Vec<FragmentId> = copy.children(new_root).collect();
        let lines = copy.lines_for(copy.get(new_root).expect("copied root"));
        let items = copy.line_items(&lines[0]);
        assert_eq!(items, &[atom(children[1]), atom(children[0])]);
    }
    #[test]
    fn replace_fragment_content_detaches_old_children() {
        let mut tree = FragmentTree::new();
        let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let old_node = NodeId::from_index(10).expect("node");
        let child_node = NodeId::from_index(5).expect("node");
        let old = tree.alloc_fragment(FragmentInit::new(
            box_id(1),
            Some(old_node),
            rect(0.0, 0.0, 50.0, 20.0),
        ));
        let old_child = tree.alloc_fragment(FragmentInit::new(
            box_id(2),
            Some(child_node),
            rect(0.0, 0.0, 50.0, 20.0),
        ));
        tree.append_child(old, old_child);
        tree.append_child(root, old);
        tree.register_inline_node(child_node, old_child);
        let new = tree.alloc_fragment(FragmentInit::new(
            box_id(1),
            Some(old_node),
            rect(0.0, 0.0, 50.0, 20.0),
        ));
        let new_child = tree.alloc_fragment(FragmentInit::new(
            box_id(2),
            Some(child_node),
            rect(0.0, 0.0, 50.0, 20.0),
        ));
        tree.append_child(new, new_child);
        tree.register_inline_node(child_node, new);
        tree.replace_fragment_content(old, new);
        assert!(tree.is_detached(old_child));
        assert!(!tree.is_detached(old) && !tree.is_detached(new_child));
        assert_eq!(tree.fragments_for_node(child_node), &[new_child]);
        assert_eq!(tree.inline_fragment_for_node(child_node), Some(old));
        assert_eq!(tree.fragments_for_node(old_node), &[old]);
        assert_eq!(
            tree.get(old_child).map(|f| f.node_id),
            Some(Some(child_node))
        );
    }

    #[test]
    fn replaced_content_leaves_the_box_as_its_container_made_it() {
        let mut tree = FragmentTree::new();
        let old = tree.alloc_fragment(empty_fragment(1, Some(1)));
        let new = tree.alloc_fragment(empty_fragment(1, Some(1)));
        let child = tree.alloc_fragment(empty_fragment(2, Some(2)));
        tree.append_child(new, child);
        let padding = PhysicalEdges {
            left: 7.0,
            ..Default::default()
        };
        let place = rect(3.0, 4.0, 90.0, 150.0);
        tree.get_mut(old).expect("old").border_rect = place;
        tree.set_padding(old, padding);
        tree.set_visibility_hidden(old, true);
        tree.replace_fragment_content(old, new);
        let fragment = tree.get(old).expect("old");
        assert_eq!(fragment.border_rect, place);
        assert_eq!(fragment.padding(&tree), padding);
        assert!(fragment.visibility_hidden());
        assert_eq!(tree.children(old).collect::<Vec<_>>(), [child]);
        assert_eq!(tree.get(child).and_then(|child| child.parent), Some(old));
    }

    #[test]
    fn replace_fragment_content_removes_detached_inline_mappings() {
        let mut tree = FragmentTree::new();
        let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let old = tree.alloc_fragment(empty_fragment(1, Some(1)));
        tree.append_child(root, old);
        let mut detached_nodes = Vec::new();
        for index in 0..12u32 {
            let node = NodeId::from_index(100 + index).expect("node");
            let frag = tree.alloc_fragment(FragmentInit::new(
                box_id(10 + index),
                Some(node),
                rect(0.0, 0.0, 10.0, 10.0),
            ));
            tree.append_child(old, frag);
            tree.register_inline_node(node, frag);
            detached_nodes.push((node, frag));
        }
        let keep_node = NodeId::from_index(200).expect("node");
        let new = tree.alloc_fragment(empty_fragment(1, Some(1)));
        let keep_frag = tree.alloc_fragment(FragmentInit::new(
            box_id(2),
            Some(keep_node),
            rect(0.0, 0.0, 10.0, 10.0),
        ));
        tree.append_child(new, keep_frag);
        tree.register_inline_node(keep_node, new);
        tree.replace_fragment_content(old, new);
        for (node, frag) in detached_nodes {
            assert_eq!(tree.inline_fragment_for_node(node), None);
            assert!(tree.fragments_for_node(node).is_empty(), "frag {frag:?}");
        }
        assert_eq!(tree.inline_fragment_for_node(keep_node), Some(old));
        assert_eq!(tree.fragments_for_node(keep_node), &[keep_frag]);
    }

    #[test]
    fn every_inline_lookup_follows_replaced_content() {
        let mut tree = FragmentTree::new();
        let [link, text, letter] = [5, 6, 7].map(|index| NodeId::from_index(index).expect("node"));
        let [(old, old_child), (new, new_child)] = [(); 2].map(|()| {
            let block = tree.alloc_fragment(empty_fragment(1, None));
            let child = tree.alloc_fragment(empty_fragment(2, None));
            tree.append_child(block, child);
            tree.register_split_part(link, block);
            tree.register_inline_node(text, block);
            tree.register_inline_node_extra(text, child);
            tree.register_letter_node(letter, child);
            (block, child)
        });
        tree.replace_fragment_content(old, new);
        assert!(tree.is_detached(old_child));
        assert_eq!(tree.split_parts(link).as_slice(), [old]);
        let lookup = |node| tree.inline_fragments_for_node(node).collect::<Vec<_>>();
        assert_eq!(lookup(text), [old, new_child]);
        assert_eq!(lookup(letter), [new_child]);
    }

    #[test]
    fn a_node_forgets_its_fragments_in_any_order() {
        let node = NodeId::from_index(7).expect("node");
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
            let mut tree = FragmentTree::new();
            let ids = [0, 1, 2].map(|index| tree.alloc_fragment(empty_fragment(index, Some(7))));
            let mut left = ids.to_vec();
            for index in order {
                tree.unregister_node(Some(node), ids[index]);
                left.retain(|&id| id != ids[index]);
                assert_eq!(tree.fragments_for_node(node), left, "{order:?}");
            }
        }
    }

    #[test]
    fn rollback_removes_only_new_inline_mappings() {
        let mut tree = FragmentTree::new();
        let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let kept_node = NodeId::from_index(7).expect("node");
        tree.register_inline_node(kept_node, root);
        let mark = tree.mark();
        let probe = tree.alloc_fragment(empty_fragment(1, Some(1)));
        tree.rollback(mark);
        assert_eq!(tree.inline_fragment_for_node(kept_node), Some(root));
        assert!(tree.get(probe).is_none());
        let mark = tree.mark();
        let probe = tree.alloc_fragment(empty_fragment(2, Some(2)));
        let probe_node = NodeId::from_index(8).expect("node");
        tree.register_inline_node(probe_node, probe);
        tree.rollback(mark);
        assert_eq!(tree.inline_fragment_for_node(probe_node), None);
        assert_eq!(tree.inline_fragment_for_node(kept_node), Some(root));
    }

    #[test]
    fn rollback_removes_only_new_letter_mappings() {
        let mut tree = FragmentTree::new();
        let node = |index| NodeId::from_index(index).expect("node");
        let kept = tree.alloc_fragment(empty_fragment(0, None));
        tree.register_letter_node(node(7), kept);
        let mark = tree.mark();
        let probe = tree.alloc_fragment(empty_fragment(1, None));
        tree.register_letter_node(node(8), probe);
        tree.register_inline_node(node(7), probe);
        tree.rollback(mark);
        assert_eq!(tree.inline_fragments_for_node(node(8)).count(), 0);
        let left: Vec<FragmentId> = tree.inline_fragments_for_node(node(7)).collect();
        assert_eq!(left, [kept]);
    }

    #[test]
    fn a_new_fragment_inherits_nothing_from_the_freed_one_with_its_id() {
        let mut tree = FragmentTree::new();
        tree.alloc_fragment(empty_fragment(0, None));
        let mark = tree.mark();
        let probe = tree.alloc_fragment(empty_fragment(1, None));
        tree.drop_subtree(probe);
        assert!(tree.is_detached(probe));
        tree.rollback(mark);
        let next = tree.alloc_fragment(empty_fragment(2, None));
        assert_eq!(next, probe, "the slot is used again");
        assert!(!tree.is_detached(next));
        tree.compact(&mut crate::round_grid::RoundBackup::default());
        assert!(tree.get(next).is_some());
    }

    #[test]
    fn rollback_restores_split_parts_and_slices_in_order() {
        let mut tree = FragmentTree::new();
        let [link, text] = [7, 8].map(|index| NodeId::from_index(index).expect("node"));
        let kept: Vec<FragmentId> = (0..3)
            .map(|index| tree.alloc_fragment(empty_fragment(index, None)))
            .collect();
        for &part in &kept {
            tree.register_split_part(link, part);
            tree.register_inline_node_extra(text, part);
        }
        let mark = tree.mark();
        for index in [1, 3, 1] {
            let probe = tree.alloc_fragment(empty_fragment(index, None));
            tree.register_split_part(link, probe);
            tree.register_inline_node_extra(text, probe);
        }
        assert_eq!(tree.split_parts(link).len(), 4);
        tree.rollback(mark);
        assert_eq!(tree.split_parts(link).as_slice(), kept);
        let slices: Vec<FragmentId> = tree.inline_fragments_for_node(text).collect();
        assert_eq!(slices, kept);
    }

    #[test]
    fn rollback_restores_the_mapping_a_probe_replaced() {
        let mut tree = FragmentTree::new();
        let kept = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let node = NodeId::from_index(7).expect("node");
        tree.register_inline_node(node, kept);
        let mark = tree.mark();
        for index in 1..3 {
            let probe = tree.alloc_fragment(empty_fragment(index, Some(index)));
            tree.register_inline_node(node, probe);
        }
        tree.rollback(mark);
        assert_eq!(tree.inline_fragment_for_node(node), Some(kept));
    }

    #[test]
    fn node_lookups_match_for_one_two_and_nine_fragments() {
        let node = NodeId::from_index(9).expect("node id");
        for count in [1usize, 2, 9] {
            let mut tree = FragmentTree::new();
            let ids: Vec<FragmentId> = (0..count)
                .map(|index| tree.alloc_fragment(empty_fragment(index as u32, Some(9))))
                .collect();
            assert_eq!(tree.fragments_for_node(node), ids.as_slice());
            tree.register_inline_node(node, ids[0]);
            assert_eq!(tree.inline_fragment_for_node(node), Some(ids[0]));
            tree.register_inline_node(node, ids[count - 1]);
            assert_eq!(tree.inline_fragment_for_node(node), Some(ids[count - 1]));
            for &id in &ids {
                tree.unregister_node(Some(node), id);
                assert!(!tree.fragments_for_node(node).contains(&id));
            }
            assert!(tree.fragments_for_node(node).is_empty());
        }
    }

    #[test]
    fn dense_table_keeps_both_kinds_and_new_generations() {
        let node = |index, generation| NodeId::from_parts(index, generation).expect("node id");
        let frag = |index| FragmentId::from_index(index).expect("fragment id");
        let mut table = super::DenseNodeFragments::default();
        let old = node(4, 1);
        let new = node(4, 2);
        assert_eq!(table.insert(SlotKind::First, old, frag(1)), None);
        assert_eq!(table.insert(SlotKind::Inline, old, frag(2)), None);
        assert_eq!(table.get(SlotKind::Inline, &old), Some(&frag(2)));
        assert_eq!(table.remove(SlotKind::Inline, &old), Some(frag(2)));
        assert_eq!(table.get(SlotKind::First, &old), Some(&frag(1)));
        assert_eq!(table.remove(SlotKind::First, &old), Some(frag(1)));
        assert_eq!(table.len(), 0);
        assert_eq!(table.insert(SlotKind::First, old, frag(3)), None);
        assert_eq!(table.insert(SlotKind::First, new, frag(4)), None);
        assert_eq!(table.get(SlotKind::First, &old), None);
        assert_eq!(table.get(SlotKind::First, &new), Some(&frag(4)));
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn single_kind_fragments_never_touch_the_overflow_map() {
        let node = |index, generation| NodeId::from_parts(index, generation).expect("node id");
        let frag = |index| FragmentId::from_index(index).expect("fragment id");
        super::OVERFLOW_TAKES.with(|count| count.set(0));
        let mut table = super::DenseNodeFragments::default();
        for index in 0..9u32 {
            for kind in [SlotKind::First, SlotKind::Inline] {
                let id = node(index + u32::from(kind == SlotKind::Inline) * 9, 1);
                assert_eq!(table.insert(kind, id, frag(index)), None);
                assert_eq!(table.remove(kind, &id), Some(frag(index)));
            }
        }
        assert_eq!(super::OVERFLOW_TAKES.with(|count| count.get()), 0);
        assert_eq!(table.insert(SlotKind::First, node(20, 1), frag(30)), None);
        assert_eq!(table.insert(SlotKind::Inline, node(20, 1), frag(31)), None);
        assert_eq!(super::OVERFLOW_TAKES.with(|count| count.get()), 0);
        assert_eq!(table.insert(SlotKind::First, node(20, 2), frag(32)), None);
        assert_eq!(super::OVERFLOW_TAKES.with(|count| count.get()), 1);
        assert_eq!(table.get(SlotKind::First, &node(20, 2)), Some(&frag(32)));
        assert_eq!(table.remove(SlotKind::Inline, &node(20, 1)), Some(frag(31)));
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn dense_table_matches_map_under_random_operations() {
        let node = |index, generation| NodeId::from_parts(index, generation).expect("node");
        let indices = [0u32, 1, 63, 1024, 1025, 2048, 2050, 3071];
        let mut table = super::DenseNodeFragments::default();
        let mut model: HashMap<(SlotKind, u32), (u8, FragmentId)> = HashMap::new();
        for step in 0..400u32 {
            let mix = |salt: u32| step.wrapping_mul(2_654_435_761) ^ salt.wrapping_mul(40_503);
            let index = indices[mix(1) as usize % indices.len()];
            let generation = 1 + mix(2) as u8 % 2;
            let kind = [SlotKind::First, SlotKind::Inline][mix(3) as usize % 2];
            let id = fragment_id(mix(4) % 500);
            match mix(5) % 10 {
                0..=4 => {
                    let old = model.insert((kind, index), (generation, id));
                    let expected = old.filter(|(g, _)| *g == generation).map(|(_, id)| id);
                    assert_eq!(table.insert(kind, node(index, generation), id), expected);
                }
                5..=7 => {
                    let hit = model.get(&(kind, index)).map(|e| e.0) == Some(generation);
                    let expected = hit.then(|| model.remove(&(kind, index)).expect("entry").1);
                    assert_eq!(table.remove(kind, &node(index, generation)), expected);
                }
                _ => {
                    let keep = [SlotKind::First, SlotKind::Inline][mix(6) as usize % 2];
                    table.retain(keep, |found| *found != id);
                    model.retain(|(k, _), (_, found)| *k != keep || *found != id);
                }
            }
            assert_eq!(table.len(), model.len(), "len at step {step}");
            for (&(kind, index), &(generation, id)) in &model {
                assert_eq!(table.get(kind, &node(index, generation)), Some(&id));
            }
            for kind in [SlotKind::First, SlotKind::Inline] {
                let got: HashSet<_> = table.iter(kind).collect();
                let want: HashSet<_> = model
                    .iter()
                    .filter(|((k, _), _)| *k == kind)
                    .filter_map(|(&(_, i), &(g, id))| NodeId::from_parts(i, g).map(|n| (n, id)))
                    .collect();
                assert_eq!(got, want, "iter at step {step}");
            }
        }
    }

    #[test]
    fn dense_retain_drops_empty_chunks_and_keeps_mixed_ones() {
        let node = |index| NodeId::from_index(index).expect("node");
        let mut table = super::DenseNodeFragments::default();
        let chunk = super::NODE_CHUNK_LEN as u32;
        let (inline_only, mixed) = (node(chunk + 1), node(2 * chunk + 3));
        table.insert(SlotKind::Inline, inline_only, fragment_id(1));
        table.insert(SlotKind::First, mixed, fragment_id(2));
        table.insert(SlotKind::Inline, mixed, fragment_id(3));
        table.retain(SlotKind::Inline, |_| false);
        assert!(table.chunks[1].is_none() && table.chunks[2].is_some());
        assert_eq!((table.len(), table.iter(SlotKind::Inline).count()), (1, 0));
        assert_eq!(table.get(SlotKind::First, &mixed), Some(&fragment_id(2)));
        table.insert(SlotKind::First, node(2 * chunk), fragment_id(4));
        table.remove(SlotKind::First, &mixed);
        assert!(table.chunks[2].is_some(), "another node is left");
        table.remove(SlotKind::First, &node(2 * chunk));
        assert!(table.chunks[2].is_none() && table.len() == 0);
    }

    #[test]
    fn registering_the_same_text_twice_keeps_the_log_and_follows_a_move() {
        let mut tree = FragmentTree::new();
        let node = NodeId::from_index(7).expect("node");
        let first = tree.alloc_fragment(empty_fragment(1, None));
        let second = tree.alloc_fragment(empty_fragment(2, None));
        let mark = tree.mark();
        tree.register_inline_node(node, first);
        assert_eq!(tree.inline_log.len(), 1);
        tree.register_inline_node(node, first);
        assert_eq!(
            tree.inline_log.len(),
            1,
            "the same text is not logged twice"
        );
        assert_eq!(tree.inline_fragment_for_node(node), Some(first));
        tree.register_inline_node(node, second);
        assert_eq!(tree.inline_log.len(), 2);
        assert_eq!(tree.inline_fragment_for_node(node), Some(second));
        tree.rollback(mark);
        assert_eq!(tree.inline_fragment_for_node(node), None);
    }

    #[test]
    fn rare_records_share_for_one_two_and_nine_fragments() {
        let padding = edges(1.0, 2.0, 3.0, 4.0);
        for count in [1usize, 2, 9] {
            let mut tree = FragmentTree::new();
            let ids: Vec<FragmentId> = (0..count)
                .map(|index| {
                    tree.alloc_fragment(empty_fragment(index as u32, None).padding(padding))
                })
                .collect();
            assert_eq!(tree.rare.len(), 1, "{count} fragments share one record");
            for &id in &ids {
                assert_eq!(tree.get(id).expect("fragment").padding(&tree), padding);
            }
        }
        let positive = super::FragmentRare {
            padding: edges(0.0, -0.0, 1.0, 2.0),
            ..Default::default()
        };
        let negative = super::FragmentRare {
            padding: edges(-0.0, 0.0, 1.0, 2.0),
            ..Default::default()
        };
        assert_eq!(super::rare_hash(&positive), super::rare_hash(&negative));
        let changed = super::FragmentRare {
            padding: edges(0.0, 0.0, 1.0, 2.5),
            ..positive
        };
        assert_ne!(super::rare_hash(&positive), super::rare_hash(&changed));
        let mut tree = FragmentTree::new();
        let first = tree.alloc_fragment(empty_fragment(0, None).padding(padding));
        let second = tree.alloc_fragment(empty_fragment(1, None).padding(padding));
        assert_eq!(tree.rare.len(), 1);
        tree.set_padding(first, edges(5.0, 5.0, 5.0, 5.0));
        assert_eq!(tree.rare.len(), 2);
        assert_eq!(
            tree.get(first).expect("first").padding(&tree),
            edges(5.0, 5.0, 5.0, 5.0)
        );
        assert_eq!(tree.get(second).expect("second").padding(&tree), padding);
    }

    #[test]
    fn a_text_in_a_freed_block_lays_out_again_with_its_record() {
        let mut tree = FragmentTree::new();
        let space = crate::context::ConstraintSpace::default();
        let block = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let text_node = NodeId::from_index(1).expect("node");
        let text = tree.alloc_fragment(
            FragmentInit::new(box_id(1), Some(text_node), rect(0.0, 0.0, 100.0, 20.0))
                .payload(FragmentPayload::EvictedInline { line_count: 1 }),
        );
        tree.append_child(block, text);
        tree.keep_evicted_layout(text, &space, 12.0);
        tree.register_split_part(text_node, text);
        let ends = tree.evicted_layout(text).map(|layout| layout.lines_end);
        assert_eq!(ends, Some(12.0));
        let mut cache = LayoutCache::new();
        let mut freed = vec![text];
        tree.free_block_children(None, block, &mut freed, &space, &mut cache);
        assert!(tree.is_freed_block(block));
        assert!(tree.get(text).is_none());
        assert!(tree.evicted_layout(text).is_none());
        assert!(tree.split_parts(text_node).is_empty());
        assert_eq!(
            tree.freed_block(block).map(|record| record.child_count),
            Some(1)
        );
        let again = tree.alloc_fragment(
            FragmentInit::new(box_id(1), Some(text_node), rect(0.0, 0.0, 100.0, 20.0))
                .payload(FragmentPayload::EvictedInline { line_count: 1 }),
        );
        tree.keep_evicted_layout(again, &space, 12.0);
        let ends = tree.evicted_layout(again).map(|layout| layout.lines_end);
        assert_eq!(ends, Some(12.0));
        assert_eq!(tree.fragments_for_node(text_node), &[again]);
    }
}
